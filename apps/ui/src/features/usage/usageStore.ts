import { useSyncExternalStore } from "react";
import type { ScopedResource } from "@/features/settingsScope/resource";
import type {
  AccountLimitsInterval,
  AccountLimitsReport,
  AccountLimitsSettings,
  AutoResumePolicy,
  FailoverOptions,
  LimitStatus,
  LimitsReport,
  ModelMergeChange,
  ModelPriceOverride,
  ProtoError,
  Resets,
  ThreadId,
  ThreadSummary,
  Usage,
  UsageBucket,
  UsagePrices,
  UsageRange,
  UsageReport,
  UsageScope,
} from "@/gen";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { onAccountLimitsFrame, onProxyFrame, onUsageFrame } from "@/lib/client/frames";
import { trimModelId } from "@/lib/model-id";
import {
  applyLimitObservation,
  applyResumeSchedule,
  getState as getAppState,
  getClient,
  onAppEvent,
  onClientChange,
} from "@/lib/store/appStore";

export type RangeKey = "today" | "14d" | "30d" | "all";
export type GroupKey = "harness" | "model";
export type ChartMetric = "tokens" | "cost";
/** Activity is what ran; Limits is how much each account has left. */
export type UsageView = "activity" | "limits";

export type LiveUsage = {
  thread_id: ThreadId;
  run_id: string | null;
  usage: Usage;
  ttft_ms: number | null;
  tps: number | null;
  /** Output tokens counted from the streamed text until the harness reports them. */
  estimated_tokens: number;
  /** Tokens the conversation holds now, when the harness reported them. */
  context_tokens: number | null;
  /** The model's context window, when known. */
  context_window: number | null;
  elapsed_ms: number;
  tool_ms: number;
  at: string;
};

export type UsageQuery = {
  view: UsageView;
  scope: UsageScope;
  scopeId: string | null;
  range: RangeKey;
  groupBy: GroupKey;
  tableView: boolean;
  metric: ChartMetric;
};

export type UsageState = {
  query: UsageQuery;
  report: UsageReport | null;
  /**
   * The client the report on screen was read through. Row actions are bound
   * to it, so a change offered from one machine's rows never reaches another.
   */
  reportGeneration: number;
  reportLoading: boolean;
  reportError: ProtoError | null;
  limits: LimitsReport | null;
  limitsLoading: boolean;
  limitsError: ProtoError | null;
  resets: Resets | null;
  resetsLoading: boolean;
  resetsError: ProtoError | null;
  /** How much is left on each account, as the daemon last read it. */
  accountLimits: AccountLimitsReport | null;
  accountLimitsLoading: boolean;
  accountLimitsError: ProtoError | null;
  /** When `accountLimits` arrived, by this client's clock. */
  accountLimitsLoadedAt: number | null;
  /** How often the daemon reads every account in the background; `null` until loaded. */
  accountLimitsSettings: AccountLimitsSettings | null;
  accountLimitsSettingsSaving: boolean;
  accountLimitsSettingsError: ProtoError | null;
  /**
   * Whether this connection may change the settings (it holds admin scope).
   * An older daemon does not say: the picker is offered and goes back if the
   * daemon refuses.
   */
  accountLimitsSettingsEditable: boolean;
  /** The daemon predates account limits (`hello.account_limits`); nothing is asked. */
  accountLimitsUnsupported: boolean;
  live: Record<ThreadId, LiveUsage>;
  /** Custom model prices, as the daemon last said. */
  prices: UsagePrices | null;
  pricesLoading: boolean;
  pricesSaving: boolean;
  pricesError: ProtoError | null;
  /** The daemon predates custom prices (`hello.usage_prices`). */
  pricesUnsupported: boolean;
  /**
   * Hide (`true`) or show (`false`) changes sent and not yet answered, by
   * model. The page shows them at once; `prices.hidden` stays what the
   * daemon last confirmed, so a refused change simply drops out.
   */
  hiddenPending: Record<string, boolean>;
  pending: Record<ThreadId, "cancel" | "resume" | "failover" | undefined>;
  /** What each limit-hit thread could fail over to, as the daemon last said. */
  failover: Record<ThreadId, FailoverOptions | undefined>;
  actionError: ProtoError | null;
  policySaving: boolean;
  policyError: ProtoError | null;
  lastLoadedAt: number | null;
};

const DAY = 24 * 60 * 60 * 1000;

/** The presentation filter is only a `since`; all accounting stays in Rust. */
export function rangeFor(key: RangeKey, now = Date.now()): UsageRange {
  if (key === "all") return { since: null, until: null };
  if (key === "today") {
    const start = new Date(now);
    start.setHours(0, 0, 0, 0);
    return { since: start.toISOString(), until: null };
  }
  const days = key === "14d" ? 14 : 30;
  return { since: new Date(now - days * DAY).toISOString(), until: null };
}

export function bucketFor(key: RangeKey): UsageBucket {
  return key === "today" ? "hour" : "day";
}

function initialState(): UsageState {
  return {
    query: {
      view: "activity",
      scope: "global",
      scopeId: null,
      range: "14d",
      groupBy: "harness",
      tableView: false,
      metric: "tokens",
    },
    report: null,
    reportGeneration: 0,
    reportLoading: false,
    reportError: null,
    limits: null,
    limitsLoading: false,
    limitsError: null,
    resets: null,
    resetsLoading: false,
    resetsError: null,
    accountLimits: null,
    accountLimitsLoading: false,
    accountLimitsError: null,
    accountLimitsLoadedAt: null,
    accountLimitsSettings: null,
    accountLimitsSettingsSaving: false,
    accountLimitsSettingsError: null,
    accountLimitsSettingsEditable: true,
    accountLimitsUnsupported: false,
    live: {},
    prices: null,
    pricesLoading: false,
    pricesSaving: false,
    pricesError: null,
    pricesUnsupported: false,
    hiddenPending: {},
    pending: {},
    failover: {},
    actionError: null,
    policySaving: false,
    policyError: null,
    lastLoadedAt: null,
  };
}

type Listener = () => void;

let state = initialState();
const listeners = new Set<Listener>();
let reportRequest = 0;
/** A background read was asked for while a foreground one was in flight. */
let reportAgainAfterLoad = false;
let accountLimitsRequest = 0;
/** Moves on with every limits read; an older answer is dropped. */
let limitsRequest = 0;
/** Moves on with every price read and save; an older answer is dropped. */
let pricesRequest = 0;
/** Price saves sent and not yet answered. */
let savesInFlight = 0;
/** Moves on with every hide or show sent. */
let hiddenSeq = 0;
/** The newest hide or show whose answer is on screen. */
let hiddenApplied = 0;
/** Which hide or show last set each model's pending value. */
const hiddenOwner = new Map<string, number>();
/** Moves on with every merge change sent. */
let mergeSeq = 0;
/** The newest merge change whose answer is on screen. */
let mergeApplied = 0;
/** Merge changes sent and not yet answered. */
let mergesInFlight = 0;
/**
 * Work tied to the client that started it (an Undo offered for its hide);
 * each runs once when that client is replaced, and is then forgotten.
 */
const clientReplaced = new Set<() => void>();

/** The client the store talks through now; a hide's Undo is bound to it. */
export function usageClientGeneration(): number {
  return clientGeneration;
}

/**
 * Runs `listener` once, when the current client is replaced (another
 * machine, a sign-in or a pairing). Returns a function that cancels it.
 */
export function onUsageClientReplaced(listener: () => void): () => void {
  clientReplaced.add(listener);
  return () => {
    clientReplaced.delete(listener);
  };
}
/**
 * Moves on whenever the transport client is replaced (a machine switch,
 * sign-in or pairing): an answer to a request made through an older client
 * describes another machine and is dropped.
 */
let clientGeneration = 0;
/**
 * The latest proxy configuration revision a `profiles_changed` frame
 * announced through this client. A Limits report checked against an older
 * one (a frame queued before the edit and delivered after it) is dropped.
 */
let configRevision = 0;
/**
 * Set by a reconnect: the daemon may have restarted, so its configuration
 * revision (seeded from its clock) and its report times may both be behind
 * the ones seen before. The next report is taken whatever its time, and the
 * revision starts over.
 */
let reconnectedSinceReport = false;

/**
 * Forgets everything the Limits view learned from the previous client: its
 * report (whose "This machine" is another machine now), its freshness, its
 * capability and its settings. Requests in flight through the old client
 * are dropped when they answer.
 */
function forgetAccountLimits(): void {
  clientGeneration += 1;
  accountLimitsRequest += 1;
  // A limits read still in flight belongs to the machine left behind, and so
  // does a save: its late answer is ignored, so it must not hold "Saving…".
  limitsRequest += 1;
  savesInFlight = 0;
  configRevision = 0;
  reconnectedSinceReport = false;
  // The Activity report describes the machine left behind: its rows (and
  // the actions they offer) go, and a read still in flight is dropped.
  reportRequest += 1;
  reportAgainAfterLoad = false;
  patch({
    report: null,
    reportLoading: false,
    reportError: null,
    accountLimits: null,
    accountLimitsLoading: false,
    accountLimitsError: null,
    accountLimitsLoadedAt: null,
    accountLimitsSettings: null,
    accountLimitsSettingsSaving: false,
    accountLimitsSettingsError: null,
    accountLimitsSettingsEditable: true,
    accountLimitsUnsupported: false,
    // Prices belong to the machine, so another one's are read afresh too.
    prices: null,
    pricesLoading: false,
    pricesSaving: false,
    pricesError: null,
    pricesUnsupported: false,
    hiddenPending: {},
    // Live ticks are keyed by the thread ids of the machine left behind.
    live: {},
  });
  hiddenOwner.clear();
  hiddenApplied = hiddenSeq;
  mergeApplied = mergeSeq;
  mergesInFlight = 0;
  const replaced = [...clientReplaced];
  clientReplaced.clear();
  for (const listener of replaced) listener();
  if (usagePagesOpen > 0 && state.query.view === "activity") void loadUsage();
}

/** How many Usage pages are on screen; a proxy edit re-reads the Limits view only while one is. */
let usagePagesOpen = 0;

/**
 * How often an open Activity view reads its report again even when no turn
 * finished here: proxy rows land on their own minute-by-minute schedule, and
 * a "today" range keeps moving.
 */
export const LIVE_REFRESH_MS = 30_000;
/** Turns finishing together (a subagent fan-out) cost one read, not several. */
const LIVE_REFRESH_DEBOUNCE_MS = 400;
let liveTimer: ReturnType<typeof setInterval> | null = null;
let liveDebounce: ReturnType<typeof setTimeout> | null = null;

/** Marks the Usage page as on screen; call the returned function when it leaves. */
export function usagePageOpened(): () => void {
  usagePagesOpen += 1;
  if (usagePagesOpen === 1) {
    liveTimer = setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      refreshOpenReport();
    }, LIVE_REFRESH_MS);
  }
  return () => {
    usagePagesOpen -= 1;
    if (usagePagesOpen === 0) {
      if (liveTimer) clearInterval(liveTimer);
      if (liveDebounce) clearTimeout(liveDebounce);
      liveTimer = null;
      liveDebounce = null;
    }
  };
}

/**
 * Reads the Activity report again without the page's loading state, so the
 * numbers move in place: the refresh button does not spin and a failed read
 * keeps the report already on screen.
 */
function refreshOpenReport(): void {
  if (usagePagesOpen === 0 || state.query.view !== "activity") return;
  void loadUsage({ quiet: true });
}

/** A turn finished: its ledger row is written by now (ADR-024), so read again. */
function scheduleLiveRefresh(): void {
  if (usagePagesOpen === 0) return;
  if (liveDebounce) clearTimeout(liveDebounce);
  liveDebounce = setTimeout(() => {
    liveDebounce = null;
    refreshOpenReport();
    void loadLimits({ quiet: true });
  }, LIVE_REFRESH_DEBOUNCE_MS);
}

/** The daemon caches a read for about a minute; asking sooner returns the same report. */
const ACCOUNT_LIMITS_FRESH_MS = 60_000;

/**
 * How long a Limits read may take. A cold read legitimately waits up to the
 * daemon's 30 s per-source backstop, then up to 5 s each to share it with and
 * read other machines from Connect, so the default 10 s would give up on an
 * answer that is on its way.
 */
export const ACCOUNT_LIMITS_TIMEOUT_MS = 50_000;

/** Whether `error` is the client refusing a request an older daemon cannot parse. */
export function isUnsupported(error: unknown): boolean {
  const proto = toProtoError(error);
  return clientSource(proto)?.kind === "accountLimitsUnsupported";
}

function setState(next: UsageState): void {
  state = next;
  for (const listener of listeners) listener();
}

function patch(next: Partial<UsageState>): void {
  setState({ ...state, ...next });
}

export function getUsageState(): UsageState {
  return state;
}

export function useUsage<T>(selector: (value: UsageState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

/** Token totals plotted by the chart; cached input is already inside input. */
export function seriesTotals(report: UsageReport | null): Array<{ key: string; total: number }> {
  if (!report) return [];
  return report.series.map((series) => ({
    key: series.key,
    total: series.points.reduce(
      (sum, point) => sum + point.totals.input_tokens + point.totals.output_tokens,
      0,
    ),
  }));
}

export function totalsValue(
  totals: { input_tokens: number; output_tokens: number; cost_micros: number },
  metric: ChartMetric,
): number {
  if (metric === "cost") return totals.cost_micros / 1_000_000;
  return totals.input_tokens + totals.output_tokens;
}

/** What turns running right now have used so far, within a report's scope. */
export type RunningTotals = { input: number; output: number; cost: number; count: number };

/**
 * Adds up the live ticks of turns still running that the report would count.
 *
 * A tick counts only while its turn is the thread's running one: once the
 * turn ends its row is in the report (read again then), and counting the tick
 * too would add it twice. The report counts a turn by when it started, so a
 * turn that started before the range (yesterday, for Today) is left out.
 */
export function runningTotals(
  threads: Record<string, ThreadSummary | undefined>,
  live: Record<ThreadId, LiveUsage>,
  report: Pick<UsageReport, "scope" | "scope_id" | "range">,
): RunningTotals {
  const running: RunningTotals = { input: 0, output: 0, cost: 0, count: 0 };
  // The report's own scope and range, not the picker's: a read that failed
  // leaves an older report on screen, and only its turns may be added to it.
  const since = report.range.since;
  const from = since ? Date.parse(since) : null;
  for (const tick of Object.values(live)) {
    const thread = threads[tick.thread_id];
    if (!thread?.active_turn_id) continue;
    if (tick.run_id !== null && tick.run_id !== thread.active_turn_id) continue;
    if (from !== null && Date.parse(tick.at) - tick.elapsed_ms < from) continue;
    const scope = report.scope;
    const scopeId = report.scope_id;
    const inScope =
      scope === "global" ||
      (scope === "thread" &&
        (thread.thread_id === scopeId || thread.parent_thread_id === scopeId)) ||
      (scope === "workspace" && thread.workspace_path === scopeId) ||
      (scope === "machine" && thread.host === scopeId);
    if (!inScope) continue;
    running.input += tick.usage.input_tokens;
    running.output += tick.usage.output_tokens;
    running.cost += tick.usage.cost_micros;
    running.count += 1;
  }
  return running;
}

export async function loadUsage(options: { quiet?: boolean } = {}): Promise<void> {
  // A foreground read (the first load, a new range or scope) owns the
  // loading state, and a background one would only cancel it. Its rows may
  // predate what asked for this read (a turn that just finished), so one more
  // read follows it.
  if (options.quiet === true && state.reportLoading) {
    reportAgainAfterLoad = true;
    return;
  }
  // With no report yet there is nothing to keep on screen, so the read shows
  // its loading state like any first load.
  const quiet = options.quiet === true && state.report !== null;
  const request = ++reportRequest;
  const generation = clientGeneration;
  if (!quiet) patch({ reportLoading: true, reportError: null });
  const query = state.query;
  try {
    const response = await getClient().request({
      type: "get_usage",
      scope: query.scope,
      scope_id: query.scope === "global" ? null : query.scopeId,
      range: rangeFor(query.range),
      group_by: query.groupBy,
      bucket: bucketFor(query.range),
      series_group_by: query.groupBy,
      include_children: query.scope === "thread",
      // Models merged into one row are counted there by the daemon, so a
      // merged row's means are over every member's turns. Totals never change.
      merge_models: query.groupBy === "model",
    });
    if (
      response.type !== "usage_report" ||
      request !== reportRequest ||
      generation !== clientGeneration
    ) {
      return;
    }
    patch({
      report: response.report,
      reportGeneration: generation,
      reportLoading: false,
      reportError: null,
      lastLoadedAt: Date.now(),
    });
    rereadStaleMerges(response.report);
  } catch (error) {
    if (request !== reportRequest || generation !== clientGeneration) return;
    // A background read that fails leaves the report on screen as it was.
    if (!quiet) patch({ reportLoading: false, reportError: toProtoError(error) });
  }
  if (request === reportRequest && reportAgainAfterLoad) {
    reportAgainAfterLoad = false;
    void loadUsage({ quiet: true });
  }
}

/**
 * A merged report whose merges differ from the ones the prices carried was
 * changed since they were read (another device, or a namesake first running):
 * read the prices again, so the merge dialog and the hidden list match the
 * rows on screen.
 */
function rereadStaleMerges(report: UsageReport): void {
  const known = state.prices?.merged;
  if (report.group_by !== "model" || known === undefined) return;
  if (state.pricesLoading || mergesInFlight > 0) return;
  if (sameMerges(report.merged, known)) return;
  void loadPrices();
}

function sameMerges(a: ModelMerges | undefined, b: ModelMerges | undefined): boolean {
  const left = Object.entries(a ?? {}).filter(([, row]) => row !== undefined);
  const right = b ?? {};
  return (
    left.length === Object.values(right).filter((row) => row !== undefined).length &&
    left.every(([model, row]) => Object.hasOwn(right, model) && right[model] === row)
  );
}

export async function loadLimits(options: { quiet?: boolean } = {}): Promise<void> {
  const quiet = options.quiet === true && state.limits !== null;
  // As with the report, a background read leaves a foreground one alone.
  if (quiet && state.limitsLoading) return;
  const request = ++limitsRequest;
  const generation = clientGeneration;
  if (!quiet) patch({ limitsLoading: true, limitsError: null });
  try {
    const response = await getClient().request({ type: "get_limits" });
    if (
      generation !== clientGeneration ||
      request !== limitsRequest ||
      response.type !== "limits"
    ) {
      return;
    }
    patch({ limits: response.report, limitsLoading: false, limitsError: null });
  } catch (error) {
    if (generation !== clientGeneration || request !== limitsRequest || quiet) return;
    patch({ limitsLoading: false, limitsError: toProtoError(error) });
  }
}

/** Reads this machine's custom model prices. */
export async function loadPrices(): Promise<void> {
  const generation = clientGeneration;
  const request = ++pricesRequest;
  const started = settingsMark();
  patch({ pricesLoading: true, pricesError: null });
  try {
    const response = await getClient().request({ type: "get_usage_prices" });
    if (
      generation !== clientGeneration ||
      request !== pricesRequest ||
      response.type !== "usage_prices"
    ) {
      return;
    }
    patch({
      prices: keepNewerSettings(response.prices, started),
      pricesLoading: false,
      pricesUnsupported: false,
    });
  } catch (error) {
    if (generation !== clientGeneration || request !== pricesRequest) return;
    const proto = toProtoError(error);
    patch({
      pricesLoading: false,
      pricesError: proto,
      pricesUnsupported: clientSource(proto)?.kind === "usagePricesUnsupported",
    });
  }
}

/**
 * Saves price changes: a model to its new price, or to `null` to go back to
 * the built-in one. On success the report is read again, since a price also
 * reprices past turns. Returns whether the save went through.
 */
export async function savePrices(
  changes: Record<string, ModelPriceOverride | null>,
): Promise<boolean> {
  const generation = clientGeneration;
  // A read still in flight began before this save; its answer is older.
  const request = ++pricesRequest;
  const started = settingsMark();
  // Saving stays shown until the last of overlapping saves answers.
  savesInFlight += 1;
  patch({ pricesSaving: true, pricesError: null, pricesLoading: false });
  const settle = (extra: Partial<UsageState> = {}) => {
    // A save sent to the machine left behind no longer counts: the switch
    // already reset the count for the new one.
    if (generation !== clientGeneration) return;
    savesInFlight = Math.max(0, savesInFlight - 1);
    patch({ pricesSaving: savesInFlight > 0, ...extra });
  };
  try {
    const response = await getClient().request({ type: "set_usage_prices", changes });
    if (generation !== clientGeneration || response.type !== "usage_prices") {
      settle();
      return false;
    }
    settle(
      request === pricesRequest ? { prices: keepNewerSettings(response.prices, started) } : {},
    );
    void loadUsage({ quiet: true });
    return true;
  } catch (error) {
    settle({ pricesError: toProtoError(error) });
    return false;
  }
}

/** Where the hide and merge changes stood when a prices read or save began. */
type SettingsMark = { hidden: number; merges: number };

function settingsMark(): SettingsMark {
  return { hidden: hiddenSeq, merges: mergeSeq };
}

/**
 * Prices read or saved by a request that began before a hide, show or merge
 * change did, or answered while one was on its way: their hidden list or
 * merges may predate that change, so the ones on screen are kept.
 */
function keepNewerSettings(prices: UsagePrices, started: SettingsMark): UsagePrices {
  let next = prices;
  if (started.hidden !== hiddenSeq || hiddenOwner.size > 0) {
    const current = state.prices?.hidden;
    if (current !== undefined && next.hidden !== undefined) next = { ...next, hidden: current };
  }
  if (started.merges !== mergeSeq || mergesInFlight > 0) {
    const current = state.prices?.merged;
    if (current !== undefined && next.merged !== undefined) next = { ...next, merged: current };
  }
  return next;
}

/**
 * Models hidden from the Usage page's model lists: what the daemon confirmed,
 * with changes still on their way laid over it. Empty from an older daemon.
 */
export function hiddenModels(
  prices: UsagePrices | null,
  pending: Readonly<Record<string, boolean>> = {},
): ReadonlySet<string> {
  // Ids trimmed, as the daemon saves them: a ledger id with stray spaces
  // still matches its hidden entry (custom prices match the same way).
  const hidden = new Set((prices?.hidden ?? []).map((model) => trimModelId(model)));
  for (const [model, hide] of Object.entries(pending)) {
    if (hide) hidden.add(trimModelId(model));
    else hidden.delete(trimModelId(model));
  }
  return hidden;
}

/**
 * Whether this daemon can hide models: it reports `hidden` with its prices.
 * An older daemon omits it, and the page does not offer hiding.
 */
export function canHideModels(prices: UsagePrices | null): boolean {
  return prices !== null && prices.hidden !== undefined && prices.editable;
}

/**
 * Hides models from the Usage page's model lists (`true`) or shows them again
 * (`false`). The lists change at once; a refused change drops out and the
 * daemon's last answer shows again. Hiding is only a view: every total still
 * counts a hidden model. Returns whether the save went through, with the
 * daemon's error when it did not.
 */
export async function setModelsHidden(
  changes: Record<string, boolean>,
  options: {
    /**
     * Only through this client (`usageClientGeneration()` when the change was
     * offered); once it is replaced nothing is sent. An Undo passes the one
     * its hide was saved through, so it never changes another machine.
     */
    generation?: number;
    /**
     * Undoing a hide: its `mark`. The daemon shows nothing unless every model
     * is still hidden by that hide (none shown or hidden again since).
     */
    hiddenBy?: string;
    /**
     * Hiding a merged row: the row as it was seen; the daemon hides nothing
     * if its members changed since (see `setModelMerges`).
     */
    seenRows?: SeenRows;
  } = {},
): Promise<
  | {
      ok: true;
      generation: number;
      /**
       * The models whose setting this change actually changed, as the daemon
       * said; `undefined` from a daemon that does not say.
       */
      changed: string[] | undefined;
      /** This hide's mark, which its Undo names; `undefined` from an older daemon. */
      mark: string | undefined;
    }
  | { ok: false; error: ProtoError | null; changedSince?: boolean }
> {
  if (options.generation !== undefined && options.generation !== clientGeneration) {
    return { ok: false, error: null };
  }
  const generation = clientGeneration;
  const seq = ++hiddenSeq;
  const models = Object.keys(changes);
  for (const model of models) hiddenOwner.set(model, seq);
  patch({ hiddenPending: { ...state.hiddenPending, ...changes } });
  // Each model's pending value goes once the change that set it last is answered.
  const settle = (prices?: UsagePrices) => {
    if (generation !== clientGeneration) return;
    const pending = { ...state.hiddenPending };
    for (const model of models) {
      if (hiddenOwner.get(model) !== seq) continue;
      hiddenOwner.delete(model);
      delete pending[model];
    }
    // An older answer never replaces a newer one's list.
    const next: Partial<UsageState> = { hiddenPending: pending };
    if (prices && seq > hiddenApplied && state.prices) {
      hiddenApplied = seq;
      next.prices = { ...state.prices, hidden: prices.hidden ?? [] };
    }
    patch(next);
  };
  try {
    const response = await getClient().request({
      type: "set_hidden_usage_models",
      changes,
      ...(options.hiddenBy === undefined ? {} : { hidden_by: options.hiddenBy }),
      ...(options.seenRows === undefined ? {} : { seen_rows: options.seenRows }),
    });
    if (generation !== clientGeneration || response.type !== "usage_prices") {
      settle();
      return { ok: false, error: null };
    }
    settle(response.prices);
    return { ok: true, generation, changed: response.changed, mark: response.mark };
  } catch (error) {
    settle();
    if (generation !== clientGeneration) return { ok: false, error: null };
    const proto = toProtoError(error);
    // Shown or hidden again since, or a merged row whose members changed:
    // read the settings and rows again, so what is on screen is what is there.
    const changedSince = proto.code === "conflict";
    if (changedSince) {
      void loadUsage({ quiet: true });
      void loadPrices();
    }
    return { ok: false, error: proto, changedSince };
  }
}

/** Merged models: each member model id to its row's name. */
export type ModelMerges = Readonly<Partial<Record<string, string>>>;

/**
 * The rows models are merged into, by name, each with its member ids sorted.
 * Only rows of two or more count; the daemon dissolves anything smaller.
 */
export function mergedRows(merged: ModelMerges | undefined): ReadonlyMap<string, string[]> {
  const rows = new Map<string, string[]>();
  for (const [model, row] of Object.entries(merged ?? {})) {
    if (row === undefined) continue;
    const members = rows.get(row) ?? [];
    members.push(model);
    rows.set(row, members);
  }
  for (const [row, members] of rows) {
    if (members.length < 2) rows.delete(row);
    else members.sort();
  }
  return rows;
}

/**
 * Whether a "By model" row is hidden. A merged row (with `members`) is hidden
 * only when every member is; any other row when its own id is.
 */
export function isRowHidden(
  key: string,
  members: readonly string[] | undefined,
  hidden: ReadonlySet<string>,
): boolean {
  if (members && members.length > 1)
    return members.every((model) => hidden.has(trimModelId(model)));
  return hidden.has(trimModelId(key));
}

/**
 * Whether this daemon can merge models: it reports `merged` with its prices.
 * An older daemon omits it, and the page does not offer merging.
 */
export function canMergeModels(prices: UsagePrices | null): boolean {
  return prices !== null && prices.merged !== undefined && prices.editable;
}

/** What a merge change did, model by model, as the daemon answered it. */
export type MergeDelta = Readonly<Partial<Record<string, ModelMergeChange>>>;

/**
 * Merges models into one "By model" row (`model → row name`) or takes them
 * out (`model → null`). The daemon checks the whole set and answers with
 * exactly what changed; on success the report is read again, since the
 * daemon merges it. Totals and prices never change. `expected` makes the
 * change conditional, as an Undo is (see `mergeInverse`).
 */
export async function setModelMerges(
  changes: Record<string, string | null>,
  options: {
    /** Only through this client; once it is replaced nothing is sent (see `setModelsHidden`). */
    generation?: number;
    /**
     * The rows the change was built from, each with the members seen in it
     * (`seenRows`); the daemon saves nothing if any of them changed since.
     */
    seenRows?: SeenRows;
  } = {},
): Promise<
  | { ok: true; generation: number; changed: MergeDelta; merged: Record<string, string> }
  | { ok: false; error: ProtoError | null; changedSince?: boolean }
> {
  if (options.generation !== undefined && options.generation !== clientGeneration) {
    return { ok: false, error: null };
  }
  const generation = clientGeneration;
  const seq = ++mergeSeq;
  mergesInFlight += 1;
  const settle = () => {
    if (generation === clientGeneration) mergesInFlight = Math.max(0, mergesInFlight - 1);
  };
  try {
    const response = await getClient().request({
      type: "set_usage_model_merges",
      changes,
      ...(options.seenRows ? { seen_rows: options.seenRows } : {}),
    });
    settle();
    if (generation !== clientGeneration || response.type !== "usage_model_merges") {
      return { ok: false, error: null };
    }
    // An older answer never replaces a newer one's merges.
    if (seq > mergeApplied && state.prices) {
      mergeApplied = seq;
      patch({ prices: { ...state.prices, merged: response.prices.merged ?? {} } });
    }
    void loadUsage({ quiet: true });
    return {
      ok: true,
      generation,
      changed: response.changed,
      merged: definedMerges(response.prices.merged),
    };
  } catch (error) {
    settle();
    if (generation !== clientGeneration) return { ok: false, error: null };
    const proto = toProtoError(error);
    // A row the change was built from changed since it was shown: read the
    // rows and merges again, so the next try starts from what is there.
    const changedSince = proto.code === "conflict";
    if (changedSince) {
      void loadUsage({ quiet: true });
      void loadPrices();
    }
    return { ok: false, error: proto, changedSince };
  }
}

/** The rows a merge change was built from: each row's name to the members seen in it. */
export type SeenRows = Record<string, string[]>;

/**
 * The members of `row` in `merged`, trimmed and sorted, as the daemon
 * compares them (empty when there is no such row).
 */
export function rowMembers(merged: ModelMerges | undefined, row: string): string[] {
  const name = trimModelId(row);
  return Object.entries(merged ?? {})
    .filter(([, value]) => value !== undefined && trimModelId(value) === name)
    .map(([model]) => trimModelId(model))
    .sort();
}

/** `rows`, each with the members `merged` shows in it: the condition a change carries. */
export function seenRows(merged: ModelMerges | undefined, rows: Iterable<string>): SeenRows {
  return Object.fromEntries(
    [...new Set([...rows].map((row) => trimModelId(row)))].map((row) => [
      row,
      rowMembers(merged, row),
    ]),
  );
}

function definedMerges(merged: ModelMerges | undefined): Record<string, string> {
  // Own entries, so a model named "__proto__" is a key like any other.
  return Object.fromEntries(
    Object.entries(merged ?? {}).flatMap(([model, row]) =>
      row === undefined ? [] : [[model, row] as const],
    ),
  );
}

/**
 * The change that undoes `changed`: every model it moved goes back to its
 * old row, on condition every row it touched still holds what the change
 * left in it (`after`, the merges the daemon answered with). An Undo never
 * overwrites, empties or dissolves a row that changed since it was shown.
 */
export function mergeInverse(
  changed: MergeDelta,
  after: ModelMerges,
): { changes: Record<string, string | null>; seenRows: SeenRows } {
  // Own entries, so a model named "__proto__" is a key like any other.
  const moved = Object.entries(changed).flatMap(([model, change]) =>
    change === undefined ? [] : [[model, change] as const],
  );
  const rows = moved.flatMap(([, change]) =>
    [change.before, change.after].filter((row): row is string => row !== null),
  );
  return {
    changes: Object.fromEntries(moved.map(([model, change]) => [model, change.before])),
    seenRows: seenRows(after, rows),
  };
}

export async function loadResets(): Promise<void> {
  patch({ resetsLoading: true, resetsError: null });
  try {
    const response = await getClient().request({ type: "list_resets" });
    if (response.type !== "resets") return;
    patch({ resets: response.resets, resetsLoading: false, resetsError: null });
  } catch (error) {
    patch({ resetsLoading: false, resetsError: toProtoError(error) });
  }
}

/**
 * Whether `next` may replace `current`: a report the daemon assembled
 * earlier than the one on screen never does, so a slow answer cannot undo a
 * pushed frame and a late frame cannot undo a refresh.
 */
export function isNewerAccountLimits(
  next: AccountLimitsReport,
  current: AccountLimitsReport | null,
): boolean {
  if (!current) return true;
  const nextAt = Date.parse(next.checked_at);
  const currentAt = Date.parse(current.checked_at);
  if (!Number.isFinite(nextAt) || !Number.isFinite(currentAt)) return true;
  return nextAt >= currentAt;
}

/**
 * Whether a report was checked against the latest proxy configuration this
 * client has heard of. An older daemon does not say: its reports are taken.
 */
function coversLatestEdit(report: AccountLimitsReport): boolean {
  return report.config_revision === undefined || report.config_revision >= configRevision;
}

/**
 * Puts a report on screen unless it is older than the one shown or predates
 * the latest proxy edit; `true` when it was taken.
 */
function takeAccountLimits(report: AccountLimitsReport, extra: Partial<UsageState> = {}): boolean {
  if (
    !coversLatestEdit(report) ||
    (!reconnectedSinceReport && !isNewerAccountLimits(report, state.accountLimits))
  ) {
    if (Object.keys(extra).length > 0) patch(extra);
    return false;
  }
  reconnectedSinceReport = false;
  patch({
    ...extra,
    accountLimits: report,
    accountLimitsError: null,
    accountLimitsLoadedAt: Date.now(),
  });
  return true;
}

/**
 * Reads how much is left on each account. `refresh` asks the daemon to read
 * the sources again instead of answering from its cache. The report on
 * screen stays while a new one loads, and an answer to an older request
 * never replaces a newer one.
 */
export async function loadAccountLimits(refresh = false): Promise<void> {
  const request = ++accountLimitsRequest;
  patch({ accountLimitsLoading: true, accountLimitsError: null });
  try {
    const response = await getClient().request(
      { type: "get_account_limits", refresh },
      { timeoutMs: ACCOUNT_LIMITS_TIMEOUT_MS },
    );
    if (request !== accountLimitsRequest) return;
    if (response.type !== "account_limits") {
      patch({ accountLimitsLoading: false });
      return;
    }
    takeAccountLimits(response.report, {
      accountLimitsLoading: false,
      accountLimitsUnsupported: false,
    });
  } catch (error) {
    if (request !== accountLimitsRequest) return;
    if (isUnsupported(error)) {
      patch({
        accountLimitsLoading: false,
        accountLimitsError: null,
        accountLimitsUnsupported: true,
      });
      return;
    }
    patch({ accountLimitsLoading: false, accountLimitsError: toProtoError(error) });
  }
}

/** Reads how often the daemon checks every account. */
export async function loadAccountLimitsSettings(): Promise<void> {
  const generation = clientGeneration;
  try {
    const response = await getClient().request({ type: "get_account_limits_settings" });
    if (generation !== clientGeneration) return;
    if (response.type !== "account_limits_settings") return;
    patch({
      accountLimitsSettings: response.settings,
      accountLimitsSettingsError: null,
      accountLimitsSettingsEditable: response.editable ?? true,
      accountLimitsUnsupported: false,
    });
  } catch (error) {
    if (generation !== clientGeneration) return;
    if (isUnsupported(error)) {
      patch({ accountLimitsSettingsError: null, accountLimitsUnsupported: true });
      return;
    }
    patch({ accountLimitsSettingsError: toProtoError(error) });
  }
}

/**
 * Changes how often the daemon checks every account. The choice shows at
 * once and goes back to the daemon's value if it refuses (a device without
 * admin scope, for one).
 */
export async function setAccountLimitsInterval(interval: AccountLimitsInterval): Promise<boolean> {
  const previous = state.accountLimitsSettings;
  const generation = clientGeneration;
  patch({
    accountLimitsSettings: { ...(previous ?? {}), refresh_interval: interval },
    accountLimitsSettingsSaving: true,
    accountLimitsSettingsError: null,
  });
  try {
    const response = await getClient().request({
      type: "set_account_limits_settings",
      settings: { ...(previous ?? {}), refresh_interval: interval },
    });
    if (generation !== clientGeneration) return false;
    if (response.type === "account_limits_settings") {
      patch({ accountLimitsSettings: response.settings, accountLimitsSettingsSaving: false });
      return response.settings.refresh_interval === interval;
    }
    patch({ accountLimitsSettingsSaving: false });
    return false;
  } catch (error) {
    if (generation !== clientGeneration) return false;
    patch({
      accountLimitsSettings: previous,
      accountLimitsSettingsSaving: false,
      accountLimitsSettingsError: toProtoError(error),
    });
    return false;
  }
}

/** The Limits view's refresh: a fresh read of every account, plus the limit hits below it. */
export function refreshAccountLimits(): void {
  void loadAccountLimits(true);
  void loadLimits();
  void loadResets();
}

export function setView(view: UsageView): void {
  if (view === state.query.view) return;
  patch({ query: { ...state.query, view } });
  if (view === "limits") loadAccountLimitsIfStale();
}

/** Opens the Limits view on a report no older than the daemon's own cache. */
export function loadAccountLimitsIfStale(now = Date.now()): void {
  const loadedAt = state.accountLimitsLoadedAt;
  if (state.accountLimitsLoading) return;
  if (loadedAt !== null && now - loadedAt < ACCOUNT_LIMITS_FRESH_MS) return;
  void loadAccountLimits(false);
}

export function refreshUsage(): void {
  void loadUsage();
  void loadLimits();
  void loadResets();
  // The custom prices and the hidden list: a read that failed is tried again.
  void loadPrices();
}

export function setScope(scope: UsageScope): void {
  const thread = selectedThread();
  const query: UsageQuery = {
    ...state.query,
    scope,
    scopeId: scope === "global" ? null : scopeIdFor(scope, thread),
  };
  patch({ query });
  void loadUsage();
}

export function setRange(range: RangeKey): void {
  patch({ query: { ...state.query, range } });
  void loadUsage();
}

export function setGroupBy(groupBy: GroupKey): void {
  patch({ query: { ...state.query, groupBy } });
  void loadUsage();
}

export function setTableView(tableView: boolean): void {
  patch({ query: { ...state.query, tableView } });
}

export function setMetric(metric: ChartMetric): void {
  patch({ query: { ...state.query, metric } });
}

export function selectedThread() {
  const app = getAppState();
  const threadId =
    app.ui.selectedThreadId ?? (app.ui.route.kind === "thread" ? app.ui.route.threadId : null);
  return threadId ? (app.threads[threadId] ?? null) : null;
}

function scopeIdFor(scope: UsageScope, thread: ReturnType<typeof selectedThread>): string | null {
  if (!thread) return null;
  if (scope === "thread") return thread.thread_id;
  if (scope === "workspace") return thread.workspace_path;
  if (scope === "machine") return thread.host;
  return null;
}

export async function cancelResume(threadId: ThreadId): Promise<void> {
  patch({ pending: { ...state.pending, [threadId]: "cancel" }, actionError: null });
  try {
    const response = await getClient().request({ type: "cancel_resume", thread_id: threadId });
    if (response.type === "resume_changed") applyResumeSchedule(response.schedule);
    await Promise.all([loadResets(), loadLimits()]);
  } catch (error) {
    patch({ actionError: toProtoError(error) });
  } finally {
    patch({ pending: { ...state.pending, [threadId]: undefined } });
  }
}

export async function resumeNow(threadId: ThreadId): Promise<void> {
  patch({ pending: { ...state.pending, [threadId]: "resume" }, actionError: null });
  try {
    const response = await getClient().request({ type: "resume_now", thread_id: threadId });
    if (response.type === "resume_changed") applyResumeSchedule(response.schedule);
    await Promise.all([loadResets(), loadLimits()]);
  } catch (error) {
    patch({ actionError: toProtoError(error) });
  } finally {
    patch({ pending: { ...state.pending, [threadId]: undefined } });
  }
}

/** Asks the daemon where a limit-hit thread could go, and keeps the answer. */
export async function loadFailoverOptions(threadId: ThreadId): Promise<void> {
  try {
    const response = await getClient().request({
      type: "list_failover_options",
      thread_id: threadId,
    });
    if (response.type === "failover_options") {
      patch({ failover: { ...state.failover, [threadId]: response.options } });
    }
  } catch (error) {
    patch({ actionError: toProtoError(error) });
  }
}

/**
 * Resumes a limit-hit thread now on another model or account. `choice` is one
 * of the daemon's options; `null` takes the daemon's default.
 */
export async function failOver(
  threadId: ThreadId,
  choice: { model: string; account: string | null } | null,
): Promise<void> {
  patch({ pending: { ...state.pending, [threadId]: "failover" }, actionError: null });
  try {
    const response = await getClient().request({
      type: "fail_over",
      thread_id: threadId,
      model: choice?.model ?? null,
      account: choice?.account ?? null,
    });
    if (response.type === "resume_changed") applyResumeSchedule(response.schedule);
    patch({ failover: { ...state.failover, [threadId]: undefined } });
    await Promise.all([loadResets(), loadLimits()]);
  } catch (error) {
    patch({ actionError: toProtoError(error) });
  } finally {
    patch({ pending: { ...state.pending, [threadId]: undefined } });
  }
}

export async function setAutoResumePolicy(policy: AutoResumePolicy): Promise<boolean> {
  patch({ policySaving: true, policyError: null });
  try {
    await getClient().request({ type: "set_auto_resume_policy", policy });
    await loadLimits();
    return true;
  } catch (error) {
    patch({ policyError: toProtoError(error) });
    return false;
  } finally {
    patch({ policySaving: false });
  }
}

let watching = false;
let unbindReady: (() => void) | null = null;

/**
 * Follows `client`'s reconnects. A reconnect may reach a restarted daemon,
 * whose revision and clock can be behind the old one's (a clock corrected
 * backwards): the revision starts over, the next report is taken whatever
 * its time, and the report shown is no longer fresh.
 */
function followReconnects(client: ReturnType<typeof getClient>): void {
  unbindReady?.();
  unbindReady = client.onReady((info) => {
    if (!info.reconnected || client !== getClient()) return;
    configRevision = 0;
    reconnectedSinceReport = true;
    patch({ accountLimitsLoadedAt: null });
    // The page's own online handler may have run first and skipped the read
    // while the old report still counted as fresh; read again here.
    rereadOpenLimits();
  });
}

/** Reads account limits again when the Limits view is on screen. */
function rereadOpenLimits(): void {
  if (usagePagesOpen > 0 && state.query.view === "limits" && !state.accountLimitsUnsupported) {
    void loadAccountLimits(false);
  }
}

/** Subscribes once for the life of the app; ticks arrive outside the journal. */
export function startUsageWatch(): void {
  if (watching) return;
  watching = true;
  // A new client talks to another machine (or the same one afresh): what
  // the Limits view showed is forgotten and read again from it.
  onClientChange((client) => {
    forgetAccountLimits();
    followReconnects(client);
  });
  followReconnects(getClient());
  // Each background read and each refresh arrives whole; an older one is
  // dropped, and so is one a replaced client received.
  onAccountLimitsFrame((report, source) => {
    if (source !== undefined && source !== getClient()) return;
    takeAccountLimits(report);
  });
  // A proxy profile edit (or routing toggle) clears the daemon's cache, so
  // the report on screen may list a profile that changed: it is no longer
  // fresh, and the Limits view, when open, reads again.
  onProxyFrame((event) => {
    if (event.type !== "profiles_changed") return;
    configRevision = Math.max(configRevision, event.config_revision ?? 0);
    patch({ accountLimitsLoadedAt: null });
    rereadOpenLimits();
  });
  // A finished turn has written its ledger row before the event arrives, so
  // an open Activity view reads its report again and moves with the threads.
  // A replayed completion is history the report already holds.
  onAppEvent((envelope) => {
    if (envelope.replayed) return;
    if (envelope.event.type === "turn_completed") scheduleLiveRefresh();
  });
  onUsageFrame((event) => {
    if (event.type === "usage_tick") {
      setState({
        ...state,
        live: {
          ...state.live,
          [event.thread_id]: {
            thread_id: event.thread_id,
            run_id: event.run_id,
            usage: event.usage,
            ttft_ms: event.ttft_ms ?? null,
            tps: event.tps,
            // An older daemon sends none of these.
            estimated_tokens: event.estimated_tokens ?? 0,
            context_tokens: event.context_tokens ?? null,
            context_window: event.context_window ?? null,
            elapsed_ms: event.elapsed_ms,
            tool_ms: event.tool_ms,
            at: event.at,
          },
        },
      });
      return;
    }
    if (event.type === "limit_status") {
      applyLimitObservation(event.status);
      const report = state.limits;
      if (report) {
        const limits: LimitStatus[] = [
          event.status,
          ...report.limits.filter(
            (limit) =>
              limit.observed_at !== event.status.observed_at ||
              limit.thread_id !== event.status.thread_id,
          ),
        ].slice(0, 40);
        setState({ ...state, limits: { ...report, limits } });
      }
      void loadResets();
      return;
    }
    applyResumeSchedule(event.schedule);
    void loadResets();
  });
}

export function resetUsageStoreForTests(): void {
  state = initialState();
  if (liveTimer) clearInterval(liveTimer);
  if (liveDebounce) clearTimeout(liveDebounce);
  liveTimer = null;
  liveDebounce = null;
  usagePagesOpen = 0;
  reportRequest += 1;
  reportAgainAfterLoad = false;
  accountLimitsRequest += 1;
  limitsRequest += 1;
  pricesRequest += 1;
  savesInFlight = 0;
  hiddenOwner.clear();
  hiddenApplied = hiddenSeq;
  mergeApplied = mergeSeq;
  mergesInFlight = 0;
  clientReplaced.clear();
  configRevision = 0;
  reconnectedSinceReport = false;
  for (const listener of listeners) listener();
}

/**
 * The auto-resume policy as Settings edits it (ADR-159): on every computer in
 * the Settings scope. The daemon answers a save with nothing, so a stored
 * policy is the one sent.
 */
export type ScopedAutoResumePolicy = AutoResumePolicy & {
  /** How many limits the computer has seen; read with the policy, never sent. */
  observed: number;
};

export const autoResumePolicyResource: ScopedResource<ScopedAutoResumePolicy> = {
  id: "auto-resume-policy",
  supported: () => true,
  read: async (client) => {
    const response = await client.request({ type: "get_limits" });
    if (response.type !== "limits") throw new Error(response.type);
    return { ...response.report.policy, observed: response.report.limits.length };
  },
  write: async (client, next) => {
    const { observed, ...policy } = next;
    await client.request({ type: "set_auto_resume_policy", policy });
    return next;
  },
  saved: (key) => {
    if (key === getAppState().focus) void loadLimits({ quiet: true });
  },
};

/** How often a computer reads every account, with whether this device may change it. */
export type ScopedAccountLimitsSettings = AccountLimitsSettings & {
  editable: boolean;
  /** The daemon is older than account limits: there is nothing to set. */
  unsupported: boolean;
};

export const accountLimitsSettingsResource: ScopedResource<ScopedAccountLimitsSettings> = {
  id: "account-limits-settings",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  supported: () => true,
  read: async (client) => {
    try {
      const response = await client.request({ type: "get_account_limits_settings" });
      if (response.type !== "account_limits_settings") throw new Error(response.type);
      return { ...response.settings, editable: response.editable ?? true, unsupported: false };
    } catch (error) {
      if (!isUnsupported(error)) throw error;
      return { refresh_interval: "off", editable: false, unsupported: true };
    }
  },
  write: async (client, next) => {
    const { editable, unsupported, ...settings } = next;
    const response = await client.request({ type: "set_account_limits_settings", settings });
    if (response.type !== "account_limits_settings") throw new Error(response.type);
    return { ...response.settings, editable, unsupported };
  },
  saved: (key, value) => {
    if (key !== getAppState().focus) return;
    const { editable: _editable, unsupported: _unsupported, ...settings } = value;
    patch({ accountLimitsSettings: settings });
  },
};
