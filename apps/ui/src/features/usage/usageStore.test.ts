import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AccountLimitsReport, ProxyEvent, UsageReport, UsageStreamEvent } from "@/gen";

const request = vi.fn();
const applyResumeSchedule = vi.fn();
const applyLimitObservation = vi.fn();

/** The client in use; a machine switch replaces it and tells the listener. */
const clients = vi.hoisted(() => ({
  current: null as unknown,
  changed: null as ((client: unknown) => void) | null,
  /** The bound client's ready listener: a reconnect calls it. */
  ready: null as ((info: { reconnected: boolean }) => void) | null,
  onReady(listener: (info: { reconnected: boolean }) => void) {
    clients.ready = listener;
    return () => {
      if (clients.ready === listener) clients.ready = null;
    };
  },
}));

const defaultClient = { request, onReady: clients.onReady };

/** The raw thread events the usage store follows. */
const appEvents = vi.hoisted(() => ({
  listener: null as
    | ((envelope: { seq: number; event: unknown; replayed?: boolean }) => void)
    | null,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => clients.current ?? defaultClient,
  onClientChange: (listener: (client: unknown) => void) => {
    clients.changed = listener;
    return () => {
      clients.changed = null;
    };
  },
  getState: () => ({
    ui: { selectedThreadId: null, route: { kind: "usage" } },
    threads: {},
  }),
  applyResumeSchedule,
  applyLimitObservation,
  onAppEvent: (
    listener: (envelope: { seq: number; event: unknown; replayed?: boolean }) => void,
  ) => {
    appEvents.listener = listener;
    return () => {
      appEvents.listener = null;
    };
  },
}));

let streaming: ((event: UsageStreamEvent) => void) | null = null;
let pushed: ((report: AccountLimitsReport, source?: unknown) => void) | null = null;
let proxied: ((event: ProxyEvent) => void) | null = null;

vi.mock("@/lib/client/frames", () => ({
  onUsageFrame: (listener: (event: UsageStreamEvent) => void) => {
    streaming = listener;
    return () => {
      streaming = null;
    };
  },
  onAccountLimitsFrame: (listener: (report: AccountLimitsReport, source?: unknown) => void) => {
    pushed = listener;
    return () => {
      pushed = null;
    };
  },
  onProxyFrame: (listener: (event: ProxyEvent) => void) => {
    proxied = listener;
    return () => {
      proxied = null;
    };
  },
}));

const { clientProto, ReinRequestError } = await import("@/lib/client/errors");

const {
  ACCOUNT_LIMITS_TIMEOUT_MS,
  cancelResume,
  failOver,
  loadFailoverOptions,
  getUsageState,
  loadAccountLimits,
  loadAccountLimitsIfStale,
  loadAccountLimitsSettings,
  isNewerAccountLimits,
  setAccountLimitsInterval,
  loadLimits,
  loadPrices,
  loadUsage,
  LIVE_REFRESH_MS,
  resetUsageStoreForTests,
  runningTotals,
  savePrices,
  setModelsHidden,
  canHideModels,
  hiddenModels,
  canMergeModels,
  isRowHidden,
  mergedRows,
  mergeInverse,
  rowMembers,
  seenRows,
  setGroupBy,
  setModelMerges,
  resumeNow,
  setAutoResumePolicy,
  setView,
  startUsageWatch,
  usagePageOpened,
} = await import("./usageStore");

function report(overrides: Partial<UsageReport> = {}): UsageReport {
  return {
    scope: "global",
    scope_id: null,
    range: { since: null, until: null },
    group_by: "harness",
    bucket: "day",
    series_group_by: "harness",
    totals: {
      input_tokens: 10,
      output_tokens: 5,
      cached_input_tokens: 2,
      cached_creation_tokens: 0,
      cost_micros: 0,
      ttft_ms: 0,
      tps: 0,
      wall_ms: 0,
      generation_ms: 0,
      active_ms: 0,
      idle_ms: 0,
      runtime_ms: 0,
      turns: 1,
    },
    buckets: [],
    series: [],
    groups: [],
    ...overrides,
  };
}

describe("usage store requests", () => {
  beforeEach(() => {
    request.mockReset();
    applyResumeSchedule.mockReset();
    applyLimitObservation.mockReset();
    resetUsageStoreForTests();
  });

  it("asks the daemon for a stacked series in the visible range", async () => {
    request.mockResolvedValue({ type: "usage_report", report: report() });
    await loadUsage();

    expect(request).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "get_usage",
        scope: "global",
        group_by: "harness",
        series_group_by: "harness",
        bucket: "day",
        include_children: false,
      }),
    );
    expect(getUsageState().report?.totals.input_tokens).toBe(10);
    expect(getUsageState().reportLoading).toBe(false);
  });

  it("keeps the last report on screen when a load fails", async () => {
    request.mockResolvedValueOnce({ type: "usage_report", report: report() });
    await loadUsage();
    request.mockRejectedValueOnce(new Error("daemon went away"));
    await loadUsage();

    expect(getUsageState().report).not.toBeNull();
    expect(getUsageState().reportError?.message).toContain("daemon went away");
    expect(getUsageState().reportLoading).toBe(false);
  });

  it("stores the limits report and the policy it carries", async () => {
    request.mockResolvedValue({
      type: "limits",
      report: {
        limits: [],
        policy: {
          failover: true,
          max_wait_ms: 60_000,
          prompt: "Continue.",
          jitter_ms: 5_000,
        },
      },
    });
    await loadLimits();
    expect(getUsageState().limits?.policy.prompt).toBe("Continue.");
  });
});

describe("usage stream", () => {
  beforeEach(() => {
    request.mockReset();
    applyResumeSchedule.mockReset();
    applyLimitObservation.mockReset();
    resetUsageStoreForTests();
  });

  it("keeps one live tick per thread", () => {
    startUsageWatch();
    streaming?.({
      type: "usage_tick",
      thread_id: "thr_a",
      run_id: null,
      usage: {
        input_tokens: 12,
        output_tokens: 4,
        cached_input_tokens: 0,
        cost_micros: 0,
        duration_ms: 1_000,
        generation_ms: 1_000,
        tps: 0,
      },
      ttft_ms: 420,
      tps: 4,
      estimated_tokens: 0,
      context_tokens: null,
      context_window: null,
      elapsed_ms: 1_000,
      tool_ms: 0,
      at: "2026-11-13T10:00:00Z",
    });
    expect(getUsageState().live.thr_a?.ttft_ms).toBe(420);
    expect(getUsageState().live.thr_a?.usage.output_tokens).toBe(4);
  });

  it("routes a limit observation through the app store", () => {
    startUsageWatch();
    const status = {
      thread_id: "thr_a",
      harness: "claude_code" as const,
      account: "atlas",
      provider: "anthropic",
      model: "claude-sonnet-5-5",
      reset_at: "2026-11-13T11:00:00Z",
      message: null,
      consumed: 90,
      limit: 100,
      observed_at: "2026-11-13T10:00:00Z",
      source: "harness" as const,
    };
    streaming?.({ type: "limit_status", status });
    expect(applyLimitObservation).toHaveBeenCalledWith(status);
  });

  it("pushes a resume schedule into the thread list", () => {
    startUsageWatch();
    const schedule = {
      schedule_id: "sched_1",
      thread_id: "thr_a",
      scheduled_at: "2026-11-13T10:00:00Z",
      resume_at: "2026-11-13T11:00:00Z",
      attempt: 0,
      state: "scheduled" as const,
      reason: "Known reset",
      prompt: "Continue.",
      mode_ceiling: null,
      failover: null,
      last_error: null,
    };
    streaming?.({ type: "schedule_changed", schedule });
    expect(applyResumeSchedule).toHaveBeenCalledWith(schedule);
  });
});

describe("auto-resume actions", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  it("sends Cancel and clears the pending marker", async () => {
    request.mockResolvedValue({ type: "resume_changed", schedule: null });
    await cancelResume("thr_a");
    expect(request).toHaveBeenCalledWith({ type: "cancel_resume", thread_id: "thr_a" });
    expect(getUsageState().pending.thr_a).toBeUndefined();
    expect(getUsageState().actionError).toBeNull();
  });

  it("sends Resume now and clears the pending marker", async () => {
    request.mockResolvedValue({ type: "resume_changed", schedule: null });
    await resumeNow("thr_a");
    expect(request).toHaveBeenCalledWith({ type: "resume_now", thread_id: "thr_a" });
    expect(getUsageState().pending.thr_a).toBeUndefined();
  });

  it("keeps the daemon's failover options per thread", async () => {
    const options = {
      thread_id: "thr_a",
      current_model: "claude-sonnet-5",
      default: { model: "claude-opus-5", account: null, reason: "same family" },
      options: [
        { model: "claude-opus-5", account: null, reason: "same family" },
        { model: "gpt-6.1-sol", account: "acct-b", reason: "other vendor" },
      ],
      unavailable: null,
    };
    request.mockResolvedValueOnce({ type: "failover_options", options });
    await loadFailoverOptions("thr_a");
    expect(request).toHaveBeenCalledWith({ type: "list_failover_options", thread_id: "thr_a" });
    expect(getUsageState().failover.thr_a).toEqual(options);
  });

  it("fails over to a chosen option, then forgets the stale options", async () => {
    request.mockResolvedValue({ type: "resume_changed", schedule: null });
    await failOver("thr_a", { model: "gpt-6.1-sol", account: "acct-b" });
    expect(request).toHaveBeenCalledWith({
      type: "fail_over",
      thread_id: "thr_a",
      model: "gpt-6.1-sol",
      account: "acct-b",
    });
    expect(getUsageState().pending.thr_a).toBeUndefined();
    expect(getUsageState().failover.thr_a).toBeUndefined();
  });

  it("lets the daemon pick when no choice is named", async () => {
    request.mockResolvedValue({ type: "resume_changed", schedule: null });
    await failOver("thr_a", null);
    expect(request).toHaveBeenCalledWith({
      type: "fail_over",
      thread_id: "thr_a",
      model: null,
      account: null,
    });
  });

  it("shows the daemon's refusal instead of throwing", async () => {
    request.mockRejectedValue(new Error("`gpt-x` is not an eligible failover"));
    await failOver("thr_a", { model: "gpt-x", account: null });
    expect(getUsageState().actionError?.message).toContain("not an eligible failover");
    expect(getUsageState().pending.thr_a).toBeUndefined();
  });

  it("reports a cancelled resume instead of throwing at the view", async () => {
    request.mockRejectedValue(new Error("the schedule already fired"));
    await cancelResume("thr_a");
    expect(getUsageState().actionError?.message).toContain("already fired");
    expect(getUsageState().pending.thr_a).toBeUndefined();
  });

  it("saves the policy and reports failure", async () => {
    request.mockResolvedValueOnce({ type: "ack" });
    const policy = {
      failover: false,
      max_wait_ms: 30 * 60_000,
      prompt: "Continue.",
      jitter_ms: 5_000,
    };
    expect(await setAutoResumePolicy(policy)).toBe(true);
    expect(request).toHaveBeenCalledWith({ type: "set_auto_resume_policy", policy });

    request.mockRejectedValueOnce(new Error("invalid policy"));
    expect(await setAutoResumePolicy(policy)).toBe(false);
    expect(getUsageState().policyError?.message).toContain("invalid policy");
  });
});

function accountLimits(label: string): AccountLimitsReport {
  return {
    checked_at: "2026-11-13T15:30:00Z",
    remote_state: null,
    share_failed: false,
    sources: [
      {
        id: "local",
        kind: "local",
        label,
        harnesses: ["codex"],
        state: "ok",
        detail: null,
        accounts: [],
        checked_at: "2026-11-13T15:30:00Z",
        machine: null,
        hub: null,
        stale: false,
      },
    ],
  };
}

describe("account limits", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  it("asks for a fresh read only when refreshing", async () => {
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("a") });
    await loadAccountLimits();
    // A cold read may take the daemon's whole backstop: the request waits
    // longer than the client's default.
    const timeout = { timeoutMs: ACCOUNT_LIMITS_TIMEOUT_MS };
    expect(ACCOUNT_LIMITS_TIMEOUT_MS).toBeGreaterThan(40_000);
    expect(request).toHaveBeenLastCalledWith(
      { type: "get_account_limits", refresh: false },
      timeout,
    );
    await loadAccountLimits(true);
    expect(request).toHaveBeenLastCalledWith(
      { type: "get_account_limits", refresh: true },
      timeout,
    );
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("a");
    expect(getUsageState().accountLimitsLoading).toBe(false);
  });

  it("marks an older daemon unsupported instead of failing", async () => {
    request.mockRejectedValue(
      new ReinRequestError(clientProto("unsupported", "accountLimitsUnsupported")),
    );
    await loadAccountLimits();
    expect(getUsageState().accountLimitsUnsupported).toBe(true);
    expect(getUsageState().accountLimitsError).toBeNull();
    expect(getUsageState().accountLimitsLoading).toBe(false);
    await loadAccountLimitsSettings();
    expect(getUsageState().accountLimitsSettingsError).toBeNull();
  });

  it("ignores an answer that arrives after a newer request's", async () => {
    let answerFirst: (value: unknown) => void = () => undefined;
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answerFirst = resolve;
        }),
    );
    request.mockResolvedValueOnce({ type: "account_limits", report: accountLimits("newer") });
    const first = loadAccountLimits();
    await loadAccountLimits(true);
    answerFirst({ type: "account_limits", report: accountLimits("older") });
    await first;
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("newer");
    expect(getUsageState().accountLimitsLoading).toBe(false);
  });

  it("drops a stale failure and keeps the report on screen after a newer one", async () => {
    request.mockResolvedValueOnce({ type: "account_limits", report: accountLimits("kept") });
    await loadAccountLimits();
    let failFirst: (error: Error) => void = () => undefined;
    request.mockImplementationOnce(
      () =>
        new Promise((_, reject) => {
          failFirst = reject;
        }),
    );
    request.mockResolvedValueOnce({ type: "account_limits", report: accountLimits("kept") });
    const stale = loadAccountLimits(true);
    await loadAccountLimits(true);
    failFirst(new Error("proxy timed out"));
    await stale;
    expect(getUsageState().accountLimitsError).toBeNull();
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("kept");
  });

  it("loads on the first switch to Limits and not again while fresh", async () => {
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("a") });
    setView("limits");
    expect(getUsageState().query.view).toBe("limits");
    await vi.waitFor(() => expect(getUsageState().accountLimits).not.toBeNull());
    expect(request).toHaveBeenCalledTimes(1);

    setView("activity");
    setView("limits");
    expect(request).toHaveBeenCalledTimes(1);

    loadAccountLimitsIfStale(Date.now() + 61_000);
    expect(request).toHaveBeenCalledTimes(2);
  });
});

describe("live account limits", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  const at = (label: string, checkedAt: string): AccountLimitsReport => ({
    ...accountLimits(label),
    checked_at: checkedAt,
  });

  it("orders reports by when the daemon assembled them", () => {
    const early = at("a", "2026-12-01T10:00:00Z");
    const late = at("b", "2026-12-01T10:05:00Z");
    expect(isNewerAccountLimits(early, null)).toBe(true);
    expect(isNewerAccountLimits(late, early)).toBe(true);
    expect(isNewerAccountLimits(early, late)).toBe(false);
    expect(isNewerAccountLimits(early, early)).toBe(true);
  });

  it("puts a pushed report on screen and drops one older than it", () => {
    startUsageWatch();
    pushed?.(at("background", "2026-12-01T10:05:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("background");
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();

    pushed?.(at("late", "2026-12-01T10:00:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("background");

    pushed?.(at("next", "2026-12-01T10:10:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("next");
  });

  it("keeps a pushed report over a slower answer read before it", async () => {
    startUsageWatch();
    let answer: (value: unknown) => void = () => undefined;
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const load = loadAccountLimits();
    pushed?.(at("pushed", "2026-12-01T10:05:00Z"));
    answer({ type: "account_limits", report: at("cached", "2026-12-01T10:00:00Z") });
    await load;
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("pushed");
    expect(getUsageState().accountLimitsLoading).toBe(false);
  });

  it("reads and changes the background interval", async () => {
    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
    });
    await loadAccountLimitsSettings();
    expect(request).toHaveBeenLastCalledWith({ type: "get_account_limits_settings" });
    expect(getUsageState().accountLimitsSettings?.refresh_interval).toBe("five_minutes");

    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "one_minute" },
    });
    expect(await setAccountLimitsInterval("one_minute")).toBe(true);
    expect(request).toHaveBeenLastCalledWith({
      type: "set_account_limits_settings",
      settings: { refresh_interval: "one_minute" },
    });
    expect(getUsageState().accountLimitsSettings?.refresh_interval).toBe("one_minute");
  });

  it("keeps whether this connection may change the interval", async () => {
    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
      editable: false,
    });
    await loadAccountLimitsSettings();
    expect(getUsageState().accountLimitsSettingsEditable).toBe(false);
    // An older daemon does not say: the picker stays on offer.
    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
    });
    await loadAccountLimitsSettings();
    expect(getUsageState().accountLimitsSettingsEditable).toBe(true);
  });

  it("forgets the report's freshness when a proxy profile changes, and reads again while the view is open", async () => {
    startUsageWatch();
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("before") });
    setView("limits");
    await vi.waitFor(() => expect(getUsageState().accountLimits).not.toBeNull());
    expect(request).toHaveBeenCalledTimes(1);

    // Not on screen: only the freshness goes, so the next visit asks.
    proxied?.({ type: "profiles_changed", profiles: [] });
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    expect(request).toHaveBeenCalledTimes(1);
    loadAccountLimitsIfStale();
    expect(request).toHaveBeenCalledTimes(2);
    await vi.waitFor(() => expect(getUsageState().accountLimitsLoading).toBe(false));

    // On screen: it reads again at once.
    const closed = usagePageOpened();
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("after") });
    proxied?.({ type: "profiles_changed", profiles: [] });
    expect(request).toHaveBeenCalledTimes(3);
    await vi.waitFor(() => expect(getUsageState().accountLimits?.sources[0]?.label).toBe("after"));
    closed();
    // Other proxy news leaves the report alone.
    proxied?.({ type: "models_changed", catalog: { profile_id: "p", models: [] } } as never);
    expect(request).toHaveBeenCalledTimes(3);
  });

  it("drops a Limits frame that predates the latest proxy edit, so it cannot restore freshness", async () => {
    startUsageWatch();
    const report = (
      label: string,
      revision: number | undefined,
      checkedAt: string,
    ): AccountLimitsReport => ({
      ...accountLimits(label),
      checked_at: checkedAt,
      ...(revision === undefined ? {} : { config_revision: revision }),
    });
    pushed?.(report("before", 7, "2026-12-01T10:00:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("before");
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();

    // The edit's frame overtakes a background read assembled before it.
    proxied?.({ type: "profiles_changed", profiles: [], config_revision: 8 });
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    pushed?.(report("delayed", 7, "2026-12-01T10:01:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("before");
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    // So opening Limits still reads again.
    request.mockResolvedValue({
      type: "account_limits",
      report: report("after", 8, "2026-12-01T10:02:00Z"),
    });
    loadAccountLimitsIfStale();
    expect(request).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(getUsageState().accountLimits?.sources[0]?.label).toBe("after"));
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();
    // An older daemon names no revision: its reports are taken.
    pushed?.(report("older daemon", undefined, "2026-12-01T10:03:00Z"));
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("older daemon");
  });

  it("goes back to the daemon's interval when the change is refused", async () => {
    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "five_minutes" },
    });
    await loadAccountLimitsSettings();
    request.mockRejectedValueOnce(new Error("this device may not change settings"));
    expect(await setAccountLimitsInterval("off")).toBe(false);
    expect(getUsageState().accountLimitsSettings?.refresh_interval).toBe("five_minutes");
    expect(getUsageState().accountLimitsSettingsError).not.toBeNull();
    expect(getUsageState().accountLimitsSettingsSaving).toBe(false);
  });
});

describe("switching machines", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
    clients.current = { request, name: "a", onReady: clients.onReady };
    startUsageWatch();
  });

  function switchClient(name: string): unknown {
    const next = { request, name, onReady: clients.onReady };
    clients.current = next;
    clients.changed?.(next);
    return next;
  }

  function stamped(label: string, checkedAt: string): AccountLimitsReport {
    return { ...accountLimits(label), checked_at: checkedAt };
  }

  it("drops the old machine's Activity report and any answer still on its way", async () => {
    request.mockResolvedValueOnce({ type: "usage_report", report: report({ group_by: "model" }) });
    await loadUsage();
    const first = getUsageState().reportGeneration;
    expect(getUsageState().report).not.toBeNull();
    // A read through the old client is still in flight when the switch lands.
    let answerOld: (value: unknown) => void = () => undefined;
    request.mockImplementationOnce(() => new Promise((resolve) => (answerOld = resolve)));
    const reading = loadUsage();
    switchClient("b");
    // Its rows (and the actions they offer) are gone at once.
    expect(getUsageState().report).toBeNull();
    answerOld({ type: "usage_report", report: report({ group_by: "model" }) });
    await reading;
    expect(getUsageState().report).toBeNull();
    // A read through the new client is taken, bound to it.
    request.mockResolvedValueOnce({ type: "usage_report", report: report() });
    await loadUsage();
    expect(getUsageState().report).not.toBeNull();
    expect(getUsageState().reportGeneration).toBeGreaterThan(first);
  });

  it("forgets the old machine's report, freshness, capability and settings", async () => {
    request.mockResolvedValueOnce({
      type: "account_limits",
      report: stamped("a", "2026-12-01T10:05:00Z"),
    });
    await loadAccountLimits();
    request.mockResolvedValueOnce({
      type: "account_limits_settings",
      settings: { refresh_interval: "one_minute" },
    });
    await loadAccountLimitsSettings();
    expect(getUsageState().accountLimitsSettings).not.toBeNull();

    switchClient("b");
    expect(getUsageState().accountLimits).toBeNull();
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    expect(getUsageState().accountLimitsSettings).toBeNull();

    // Within the minute a fresh view would skip: B is asked anyway, and its
    // report stands even though B's clock is behind A's.
    request.mockResolvedValueOnce({
      type: "account_limits",
      report: stamped("b", "2026-12-01T09:00:00Z"),
    });
    loadAccountLimitsIfStale();
    await vi.waitFor(() => expect(getUsageState().accountLimits?.sources[0]?.label).toBe("b"));
  });

  it("drops answers and frames that the replaced client receives", async () => {
    const old = clients.current;
    let answerOld: (value: unknown) => void = () => undefined;
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answerOld = resolve;
        }),
    );
    const pending = loadAccountLimits();
    switchClient("b");
    answerOld({ type: "account_limits", report: stamped("a", "2026-12-01T10:05:00Z") });
    await pending;
    expect(getUsageState().accountLimits).toBeNull();

    pushed?.(stamped("a", "2026-12-01T10:06:00Z"), old);
    expect(getUsageState().accountLimits).toBeNull();
    pushed?.(stamped("b", "2026-12-01T09:00:00Z"), clients.current);
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("b");
  });

  it("shows an older daemon as unsupported after a switch, with nothing of the old one", async () => {
    request.mockResolvedValueOnce({
      type: "account_limits",
      report: stamped("a", "2026-12-01T10:05:00Z"),
    });
    await loadAccountLimits();
    switchClient("b");
    request.mockRejectedValueOnce(
      new ReinRequestError(clientProto("unsupported", "accountLimitsUnsupported")),
    );
    loadAccountLimitsIfStale();
    await vi.waitFor(() => expect(getUsageState().accountLimitsUnsupported).toBe(true));
    expect(getUsageState().accountLimits).toBeNull();

    // And back: the capability is asked afresh, not remembered.
    switchClient("a");
    expect(getUsageState().accountLimitsUnsupported).toBe(false);
  });

  it("reads an open Limits view again after a reconnect, even when its report still looked fresh", async () => {
    switchClient("b");
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("before") });
    setView("limits");
    await vi.waitFor(() => expect(getUsageState().accountLimits).not.toBeNull());
    const reads = request.mock.calls.filter(([body]) => body?.type === "get_account_limits").length;

    // Not on screen: the reconnect only forgets the freshness.
    clients.ready?.({ reconnected: true });
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    expect(request.mock.calls.filter(([body]) => body?.type === "get_account_limits").length).toBe(
      reads,
    );

    // On screen: the page's online handler may already have skipped its
    // read, so the reconnect itself reads again.
    const closed = usagePageOpened();
    request.mockResolvedValue({ type: "account_limits", report: accountLimits("after") });
    clients.ready?.({ reconnected: true });
    await vi.waitFor(() => expect(getUsageState().accountLimits?.sources[0]?.label).toBe("after"));
    closed();
  });

  it("takes a restarted daemon's reports after a reconnect, though its revision and clock are behind", () => {
    const client = switchClient("b");
    const report = (label: string, revision: number, checkedAt: string): AccountLimitsReport => ({
      ...stamped(label, checkedAt),
      config_revision: revision,
    });
    // The old daemon's clock ran an hour fast; an edit raised its revision.
    pushed?.(report("old daemon", 1_000, "2026-12-01T10:00:00Z"), client);
    proxied?.({ type: "profiles_changed", profiles: [], config_revision: 1_001 });
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    pushed?.(report("old daemon, refreshed", 1_001, "2026-12-01T10:01:00Z"), client);
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();

    // A first ready is not a reconnect: nothing changes.
    clients.ready?.({ reconnected: false });
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();

    // The clock is corrected and the daemon restarts: the transport
    // reconnects, and the new daemon's revision and times are both lower.
    clients.ready?.({ reconnected: true });
    expect(getUsageState().accountLimitsLoadedAt).toBeNull();
    pushed?.(report("restarted", 900, "2026-12-01T09:05:00Z"), client);
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("restarted");
    expect(getUsageState().accountLimitsLoadedAt).not.toBeNull();
    // From then on the usual order holds again.
    pushed?.(report("delayed", 900, "2026-12-01T09:04:00Z"), client);
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("restarted");
    proxied?.({ type: "profiles_changed", profiles: [], config_revision: 901 });
    pushed?.(report("pre-edit", 900, "2026-12-01T09:06:00Z"), client);
    expect(getUsageState().accountLimits?.sources[0]?.label).toBe("restarted");
  });
});

describe("the open Activity view keeps up", () => {
  const completed = (replayed = false) =>
    appEvents.listener?.({
      seq: 9,
      replayed,
      event: { type: "turn_completed", thread_id: "thr_a", turn_id: "turn_1" },
    });
  const usageReads = () =>
    request.mock.calls.filter(([body]) => (body as { type: string }).type === "get_usage").length;

  beforeEach(() => {
    request.mockReset();
    request.mockImplementation(async (body: { type: string }) =>
      body.type === "get_limits"
        ? { type: "limits", report: { limits: [], policy: null } }
        : { type: "usage_report", report: report() },
    );
    resetUsageStoreForTests();
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("reads the report again when a turn finishes, quietly", async () => {
    startUsageWatch();
    await loadUsage();
    const close = usagePageOpened();
    const before = usageReads();

    completed();
    completed();
    expect(getUsageState().reportLoading).toBe(false);
    await vi.advanceTimersByTimeAsync(500);
    // Two turns finishing together cost one read, and the page never shows
    // its loading state for it.
    expect(usageReads()).toBe(before + 1);
    expect(getUsageState().reportLoading).toBe(false);

    // A replayed completion is history; nothing is read for it.
    completed(true);
    await vi.advanceTimersByTimeAsync(500);
    expect(usageReads()).toBe(before + 1);
    close();
  });

  it("does nothing while the page is closed, and polls while it is open", async () => {
    startUsageWatch();
    await loadUsage();
    const before = usageReads();
    completed();
    await vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS + 500);
    expect(usageReads()).toBe(before);

    const close = usagePageOpened();
    await vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS);
    expect(usageReads()).toBe(before + 1);
    close();
    await vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS * 2);
    expect(usageReads()).toBe(before + 1);
  });

  it("leaves a foreground read alone, then reads once more after it", async () => {
    startUsageWatch();
    await loadUsage();
    const close = usagePageOpened();
    const pending: { answer: ((value: unknown) => void) | null } = { answer: null };
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          pending.answer = resolve;
        }),
    );
    // A range change is in flight when a turn finishes.
    const foreground = loadUsage();
    expect(getUsageState().reportLoading).toBe(true);
    const before = usageReads();
    completed();
    await vi.advanceTimersByTimeAsync(500);
    expect(usageReads()).toBe(before);
    pending.answer?.({ type: "usage_report", report: report({ group_by: "model" }) });
    await foreground;
    expect(getUsageState().reportLoading).toBe(false);
    // The foreground rows may predate the finished turn, so one more read
    // follows it, quietly.
    await vi.advanceTimersByTimeAsync(0);
    expect(usageReads()).toBe(before + 1);
    expect(getUsageState().reportLoading).toBe(false);
    close();
  });

  it("never lets a background read cancel the very first load", async () => {
    startUsageWatch();
    const close = usagePageOpened();
    const pending: { answer: ((value: unknown) => void) | null } = { answer: null };
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          pending.answer = resolve;
        }),
    );
    const first = loadUsage();
    completed();
    await vi.advanceTimersByTimeAsync(500);
    // Nothing new was sent while the first load was in flight.
    expect(usageReads()).toBe(1);
    pending.answer?.({ type: "usage_report", report: report({ group_by: "model" }) });
    await first;
    // The first answer was taken (not discarded), then one read followed it.
    expect(usageReads()).toBe(2);
    await vi.advanceTimersByTimeAsync(0);
    expect(getUsageState().report).not.toBeNull();
    expect(getUsageState().reportError).toBeNull();
    expect(getUsageState().reportLoading).toBe(false);
    close();
  });

  it("keeps the report on screen when a background read fails", async () => {
    startUsageWatch();
    await loadUsage();
    const close = usagePageOpened();
    request.mockRejectedValueOnce(new Error("offline"));
    completed();
    await vi.advanceTimersByTimeAsync(500);
    expect(getUsageState().report).not.toBeNull();
    expect(getUsageState().reportError).toBeNull();
    close();
  });
});

describe("custom prices", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  it("saves a price and reads the report again, since past turns reprice", async () => {
    const prices = {
      overrides: {
        "claude-sonnet-5-5": {
          input_per_million: 2_000_000,
          output_per_million: 10_000_000,
          cache_read_per_million: null,
          cache_write_per_million: null,
        },
      },
      models: [{ model: "claude-sonnet-5-5", builtin: null }],
      editable: true,
    };
    request.mockImplementation(async (body: { type: string }) =>
      body.type === "set_usage_prices"
        ? { type: "usage_prices", prices }
        : { type: "usage_report", report: report() },
    );
    await loadUsage();
    const saved = await savePrices({ "claude-sonnet-5-5": prices.overrides["claude-sonnet-5-5"] });
    expect(saved).toBe(true);
    expect(getUsageState().prices).toEqual(prices);
    expect(request).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "set_usage_prices",
        changes: { "claude-sonnet-5-5": prices.overrides["claude-sonnet-5-5"] },
      }),
    );
    expect(request.mock.calls.at(-1)?.[0]).toMatchObject({ type: "get_usage" });
  });

  it("never lets a read that began before a save undo it", async () => {
    const before = { overrides: {}, models: [], editable: true };
    const after = {
      overrides: {
        m: {
          input_per_million: 1,
          output_per_million: 1,
          cache_read_per_million: null,
          cache_write_per_million: null,
        },
      },
      models: [],
      editable: true,
    };
    const pending: { answer: ((value: unknown) => void) | null } = { answer: null };
    request.mockImplementation((body: { type: string }) =>
      body.type === "get_usage_prices"
        ? new Promise((resolve) => {
            pending.answer = resolve;
          })
        : Promise.resolve(
            body.type === "set_usage_prices"
              ? { type: "usage_prices", prices: after }
              : { type: "usage_report", report: report() },
          ),
    );
    const read = loadPrices();
    await savePrices({ m: after.overrides.m });
    pending.answer?.({ type: "usage_prices", prices: before });
    await read;
    expect(getUsageState().prices).toEqual(after);
  });

  it("shows saving until the last of two overlapping saves answers", async () => {
    const answers: Array<(value: unknown) => void> = [];
    request.mockImplementation((body: { type: string }) =>
      body.type === "set_usage_prices"
        ? new Promise((resolve) => answers.push(resolve))
        : Promise.resolve({ type: "usage_report", report: report() }),
    );
    const prices = { overrides: {}, models: [], editable: true };
    const first = savePrices({ a: null });
    const second = savePrices({ b: null });
    expect(getUsageState().pricesSaving).toBe(true);
    answers[0]?.({ type: "usage_prices", prices });
    await first;
    expect(getUsageState().pricesSaving).toBe(true);
    answers[1]?.({ type: "usage_prices", prices });
    await second;
    expect(getUsageState().pricesSaving).toBe(false);
  });

  it("never lets a save from the machine left behind end the new one's", async () => {
    const answers: Array<(value: unknown) => void> = [];
    request.mockImplementation((body: { type: string }) =>
      body.type === "set_usage_prices"
        ? new Promise((resolve) => answers.push(resolve))
        : Promise.resolve({ type: "usage_report", report: report() }),
    );
    startUsageWatch();
    const prices = { overrides: {}, models: [], editable: true };
    const old = savePrices({ a: null });
    // The person switches machines while that save is in flight.
    clients.changed?.(defaultClient);
    const first = savePrices({ b: null });
    const second = savePrices({ c: null });
    answers[0]?.({ type: "usage_prices", prices });
    await old;
    answers[1]?.({ type: "usage_prices", prices });
    await first;
    expect(getUsageState().pricesSaving).toBe(true);
    answers[2]?.({ type: "usage_prices", prices });
    await second;
    expect(getUsageState().pricesSaving).toBe(false);
  });

  it("marks an older daemon as keeping no prices", async () => {
    request.mockRejectedValueOnce(
      new ReinRequestError(clientProto("unsupported", "usagePricesUnsupported")),
    );
    await loadPrices();
    expect(getUsageState().pricesUnsupported).toBe(true);
    expect(getUsageState().prices).toBeNull();
  });
});

describe("hidden models", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  const prices = (hidden?: string[]) => ({
    overrides: {},
    models: [],
    editable: true,
    ...(hidden ? { hidden } : {}),
  });
  /** What the page shows: the daemon's list with changes on their way. */
  const shown = () => {
    const current = getUsageState();
    return [...hiddenModels(current.prices, current.hiddenPending)].sort();
  };
  /** Requests answered by hand, in the order they were sent. */
  const held = () => {
    const answers: Array<{ resolve: (value: unknown) => void; reject: (error: unknown) => void }> =
      [];
    request.mockImplementation(
      () => new Promise((resolve, reject) => answers.push({ resolve, reject })),
    );
    return answers;
  };
  const refused = () =>
    new ReinRequestError(clientProto("unsupported", "usageHiddenModelsUnsupported"));

  it("hides a model at once and keeps what the daemon saved", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices([]) });
    await loadPrices();
    const answers = held();
    const saving = setModelsHidden({ "team/model-x": true });
    // The list changes before the daemon answers.
    expect(shown()).toEqual(["team/model-x"]);
    expect(request).toHaveBeenLastCalledWith({
      type: "set_hidden_usage_models",
      changes: { "team/model-x": true },
    });
    answers[0]?.resolve({ type: "usage_prices", prices: prices(["team/model-x"]) });
    expect(await saving).toMatchObject({ ok: true });
    expect(getUsageState().hiddenPending).toEqual({});
    expect(getUsageState().prices?.hidden).toEqual(["team/model-x"]);
  });

  it("puts a model back when the daemon refuses to hide it", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices(["a"]) });
    await loadPrices();
    request.mockRejectedValueOnce(refused());
    const result = await setModelsHidden({ b: true, a: false });
    expect(result.ok).toBe(false);
    expect(shown()).toEqual(["a"]);
  });

  it("puts every model back when overlapping hides are both refused", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices([]) });
    await loadPrices();
    const answers = held();
    const first = setModelsHidden({ a: true });
    const second = setModelsHidden({ b: true });
    expect(shown()).toEqual(["a", "b"]);
    // Either order: the first answer to arrive must not strand the other.
    answers[0]?.reject(refused());
    await first;
    expect(shown()).toEqual(["b"]);
    answers[1]?.reject(refused());
    await second;
    expect(shown()).toEqual([]);
    expect(getUsageState().hiddenPending).toEqual({});
  });

  it("keeps a later change when an earlier one for the same model fails", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices([]) });
    await loadPrices();
    const answers = held();
    const hide = setModelsHidden({ a: true });
    const show = setModelsHidden({ a: false });
    answers[0]?.reject(refused());
    await hide;
    // The show is still on its way and still wins.
    expect(shown()).toEqual([]);
    answers[1]?.resolve({ type: "usage_prices", prices: prices([]) });
    await show;
    expect(shown()).toEqual([]);
  });

  it("never lets an older answer undo a newer one", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices([]) });
    await loadPrices();
    const answers = held();
    const first = setModelsHidden({ a: true });
    const second = setModelsHidden({ b: true });
    answers[1]?.resolve({ type: "usage_prices", prices: prices(["a", "b"]) });
    await second;
    answers[0]?.resolve({ type: "usage_prices", prices: prices(["a"]) });
    await first;
    expect(shown()).toEqual(["a", "b"]);
  });

  it("settles a prices read that a hide overtook, and keeps the newer list", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices([]) });
    await loadPrices();
    const answers = held();
    const reading = loadPrices();
    expect(getUsageState().pricesLoading).toBe(true);
    const hiding = setModelsHidden({ a: true });
    answers[1]?.resolve({ type: "usage_prices", prices: prices(["a"]) });
    await hiding;
    // The read was sent before the hide; its list is older.
    answers[0]?.resolve({ type: "usage_prices", prices: prices([]) });
    await reading;
    expect(getUsageState().pricesLoading).toBe(false);
    expect(shown()).toEqual(["a"]);
  });

  it("offers hiding only on a daemon that keeps hidden models, to a device that may change them", () => {
    expect(canHideModels(null)).toBe(false);
    // An older daemon sends no `hidden` with its prices.
    expect(canHideModels(prices())).toBe(false);
    expect(canHideModels(prices([]))).toBe(true);
    expect(canHideModels({ ...prices([]), editable: false })).toBe(false);
  });
});

describe("merged models", () => {
  beforeEach(() => {
    request.mockReset();
    resetUsageStoreForTests();
  });

  const prices = (merged?: Record<string, string>, hidden: string[] = []) => ({
    overrides: {},
    models: [],
    editable: true,
    hidden,
    ...(merged ? { merged } : {}),
  });
  const held = () => {
    const answers: Array<{ resolve: (value: unknown) => void; reject: (error: unknown) => void }> =
      [];
    request.mockImplementation(
      () => new Promise((resolve, reject) => answers.push({ resolve, reject })),
    );
    return answers;
  };

  it("asks for a merged report only when split by model", async () => {
    request.mockResolvedValue({ type: "usage_report", report: report() });
    await loadUsage();
    expect(request).toHaveBeenLastCalledWith(expect.objectContaining({ merge_models: false }));
    setGroupBy("model");
    await vi.waitFor(() =>
      expect(request).toHaveBeenLastCalledWith(
        expect.objectContaining({ group_by: "model", merge_models: true }),
      ),
    );
  });

  it("reads rows of two or more, with their members sorted", () => {
    const rows = mergedRows({ b: "Opus", a: "Opus", lone: "Solo", "gpt-6": "gpt-6", x: "gpt-6" });
    expect([...rows]).toEqual([
      ["Opus", ["a", "b"]],
      ["gpt-6", ["gpt-6", "x"]],
    ]);
    expect(mergedRows(undefined).size).toBe(0);
  });

  it("hides a merged row only when every model in it is hidden", () => {
    const members = ["a", "b"];
    expect(isRowHidden("Opus", members, new Set(["a"]))).toBe(false);
    expect(isRowHidden("Opus", members, new Set(["a", "b"]))).toBe(true);
    // Hiding the row's name alone hides nothing: it is not a model here.
    expect(isRowHidden("Opus", members, new Set(["Opus"]))).toBe(false);
    expect(isRowHidden(" a ", undefined, new Set(["a"]))).toBe(true);
  });

  it("undoes exactly what a change did, on condition every row it touched is as it left it", () => {
    // p came from row X (which still holds q and r) into a's new row.
    expect(
      mergeInverse(
        {
          p: { before: "X", after: "a" },
          a: { before: null, after: "a" },
        },
        { p: "a", a: "a", q: "X", r: "X" },
      ),
    ).toEqual({
      changes: { p: "X", a: null },
      seenRows: { X: ["q", "r"], a: ["a", "p"] },
    });
    expect(mergeInverse({}, {})).toEqual({ changes: {}, seenRows: {} });
  });

  it("reads a row's members as the daemon compares them", () => {
    const merged = { " b ": "X", a: "X", c: "Y" };
    expect(rowMembers(merged, " X ")).toEqual(["a", "b"]);
    expect(rowMembers(merged, "Z")).toEqual([]);
    expect(seenRows(merged, ["X", " X", "Z"])).toEqual({ X: ["a", "b"], Z: [] });
  });

  it("saves merges, reads the report again and returns what changed", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices({}) });
    await loadPrices();
    const changed = { a: { before: null, after: "a" }, b: { before: null, after: "a" } };
    request.mockResolvedValueOnce({
      type: "usage_model_merges",
      prices: prices({ a: "a", b: "a" }),
      changed,
    });
    request.mockResolvedValue({ type: "usage_report", report: report() });
    const result = await setModelMerges({ a: "a", b: "a" });
    expect(result).toEqual({
      ok: true,
      generation: expect.any(Number),
      changed,
      merged: { a: "a", b: "a" },
    });
    expect(request).toHaveBeenCalledWith({
      type: "set_usage_model_merges",
      changes: { a: "a", b: "a" },
    });
    expect(getUsageState().prices?.merged).toEqual({ a: "a", b: "a" });
    await vi.waitFor(() =>
      expect(request).toHaveBeenLastCalledWith(expect.objectContaining({ type: "get_usage" })),
    );
  });

  it("sends the rows a change was built from with it", async () => {
    request.mockResolvedValueOnce({
      type: "usage_model_merges",
      prices: prices({}),
      changed: {},
    });
    request.mockResolvedValue({ type: "usage_report", report: report() });
    await setModelMerges({ a: null }, { seenRows: { Opus: ["a", "b"] } });
    expect(request).toHaveBeenCalledWith({
      type: "set_usage_model_merges",
      changes: { a: null },
      seen_rows: { Opus: ["a", "b"] },
    });
  });

  it("reads the rows again when a row changed on another device", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices({}) });
    await loadPrices();
    request.mockReset();
    request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "set_usage_model_merges") {
        throw new ReinRequestError({
          code: "conflict",
          message: "the row X changed on another device since; nothing was changed",
          hint: null,
        });
      }
      return body.type === "get_usage"
        ? { type: "usage_report", report: report() }
        : { type: "usage_prices", prices: prices({}) };
    });
    const result = await setModelMerges({ a: null }, { seenRows: { X: ["a", "b"] } });
    expect(result).toMatchObject({ ok: false, changedElsewhere: true });
    const asked = request.mock.calls.map(([body]) => body.type);
    expect(asked).toContain("get_usage");
    expect(asked).toContain("get_usage_prices");
  });

  it("reads the prices again when the report's merges were changed elsewhere", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices({}) });
    await loadPrices();
    setGroupBy("model");
    request.mockReset();
    request.mockImplementation(async (body: { type: string }) =>
      body.type === "get_usage"
        ? {
            type: "usage_report",
            report: report({ group_by: "model", merged: { a: "Opus", b: "Opus" } }),
          }
        : { type: "usage_prices", prices: prices({ a: "Opus", b: "Opus" }) },
    );
    await loadUsage();
    await vi.waitFor(() =>
      expect(getUsageState().prices?.merged).toEqual({ a: "Opus", b: "Opus" }),
    );
    const reads = () =>
      request.mock.calls.filter(([body]) => body.type === "get_usage_prices").length;
    expect(reads()).toBe(1);
    // Once they agree, a report read asks for nothing more.
    await loadUsage();
    expect(reads()).toBe(1);
  });

  it("keeps the newer merges when a prices read that began earlier answers late", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices({}) });
    await loadPrices();
    const answers = held();
    const reading = loadPrices();
    const merging = setModelMerges({ a: "a", b: "a" });
    answers[1]?.resolve({
      type: "usage_model_merges",
      prices: prices({ a: "a", b: "a" }),
      changed: {},
    });
    await merging;
    answers[0]?.resolve({ type: "usage_prices", prices: prices({}, ["z"]) });
    await reading;
    expect(getUsageState().prices?.merged).toEqual({ a: "a", b: "a" });
    // The rest of the read is taken.
    expect(getUsageState().prices?.hidden).toEqual(["z"]);
  });

  it("returns the daemon's refusal and leaves the merges as they were", async () => {
    request.mockResolvedValueOnce({ type: "usage_prices", prices: prices({ a: "X", b: "X" }) });
    await loadPrices();
    request.mockRejectedValueOnce(new Error("a is already merged into X"));
    const result = await setModelMerges({ c: "a", d: "a" });
    expect(result.ok).toBe(false);
    expect(getUsageState().prices?.merged).toEqual({ a: "X", b: "X" });
  });

  it("offers merging only on a daemon that merges, to a device that may change it", () => {
    expect(canMergeModels(null)).toBe(false);
    expect(canMergeModels(prices())).toBe(false);
    expect(canMergeModels(prices({}))).toBe(true);
    expect(canMergeModels({ ...prices({}), editable: false })).toBe(false);
  });
});

describe("turns still running", () => {
  const now = Date.parse("2026-12-04T00:10:00");
  const thread = (id: string, active: string | null, extra: Record<string, unknown> = {}) =>
    ({
      thread_id: id,
      parent_thread_id: null,
      host: "atlas",
      workspace_path: "/work",
      active_turn_id: active ?? undefined,
      ...extra,
    }) as never;
  const tick = (thread_id: string, run_id: string, elapsed_ms: number) => ({
    thread_id,
    run_id,
    usage: {
      input_tokens: 100,
      output_tokens: 10,
      cached_input_tokens: 0,
      cost_micros: 5,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: 0,
    tps: null,
    estimated_tokens: 0,
    context_tokens: null,
    context_window: null,
    elapsed_ms,
    tool_ms: 0,
    at: new Date(now).toISOString(),
  });

  it("counts running turns once, in scope and range", () => {
    const threads = {
      a: thread("a", "turn_a"),
      b: thread("b", null),
      c: thread("c", "turn_c", { workspace_path: "/other" }),
      d: thread("d", "turn_d"),
    };
    const live = {
      a: tick("a", "turn_a", 60_000),
      // b's turn ended: its row is in the report now.
      b: tick("b", "turn_b", 60_000),
      c: tick("c", "turn_c", 60_000),
      // d started before midnight, so Today does not count it.
      d: tick("d", "turn_d", 20 * 60_000),
    };
    expect(
      runningTotals(threads, live, {
        scope: "global",
        scope_id: null,
        range: { since: new Date(now - 14 * 86_400_000).toISOString(), until: null },
      }),
    ).toEqual({ input: 300, output: 30, cost: 15, count: 3 });
    expect(
      runningTotals(threads, live, {
        scope: "workspace",
        scope_id: "/work",
        // Today: from local midnight.
        range: { since: new Date(now - 10 * 60_000).toISOString(), until: null },
      }),
    ).toEqual({ input: 100, output: 10, cost: 5, count: 1 });
  });
});
