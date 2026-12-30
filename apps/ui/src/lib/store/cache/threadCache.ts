/**
 * Saved threads: what this device last saw of each daemon (ADR-094).
 *
 * The app renders from here before it has a connection, then reconciles once
 * the daemon answers. A host is keyed by the daemon's own identity (its
 * journal id, or the rein-connect machine an older daemon reports), never by
 * the address that reached it. A *target* (the active rein-connect machine,
 * a direct pairing, this computer's daemon) only points at the host it last
 * reached, so boot knows which saved host to show; the daemon's `hello`
 * confirms or replaces that guess.
 *
 * Everything is bounded: the newest {@link CACHE_LIMITS.logsPerHost} opened
 * threads per host, each log trimmed to its most recent turns within
 * {@link CACHE_LIMITS.logBytes}, {@link CACHE_LIMITS.totalBytes} across the
 * whole cache, and nothing older than {@link CACHE_LIMITS.maxAgeMs}. The least
 * recently used log goes first. Only what the daemon already sends to this
 * device is kept; no token, key or secret is ever written here.
 */

import type { Attachment, HostSummary, ThreadId, ThreadSummary } from "@/gen";

import { ownedHost, splitHost } from "@/lib/keptHost";
import type { StreamTurn, ThreadLog, TurnItem } from "../projection";
import type { CacheBackend, CacheChange, CacheRow, ReadRows, RowName, StoredRow } from "./backend";
import { allows, Fence, type Generations, isGeneration, type Pass, passOf } from "./fence";
import { redactSecrets } from "./redact";

export const CACHE_LIMITS = {
  /** Opened threads whose log is kept, per host. */
  logsPerHost: 50,
  /** The most of one thread's log kept (its newest turns). */
  logBytes: 2 * 1024 * 1024,
  /** Every saved log and list together. */
  totalBytes: 50 * 1024 * 1024,
  /** Thread summaries kept per host, most recently active first. */
  listThreads: 1_000,
  /** The most one host's saved list may take; the least active summaries go first. */
  listBytes: 4 * 1024 * 1024,
  /** A host or a log not saved or opened for this long is dropped. */
  maxAgeMs: 30 * 24 * 60 * 60 * 1000,
} as const;

export type CacheLimits = { readonly [K in keyof typeof CACHE_LIMITS]: number };

/** A thread's log as saved: the transcript, without anything in flight. */
export type SavedLog = Pick<
  ThreadLog,
  "turns" | "nextSeq" | "approvals" | "guestRequests" | "cutTurns"
> & {
  /**
   * Older turns were left out (to fit the budget, or never read: ADR-229);
   * a reconnect reads it again from the start rather than from its cursor.
   */
  truncated: boolean;
};

/** One host as boot shows it. */
export type SavedHost = {
  hostKey: string;
  /** The daemon's journal id, when it reported one. */
  journalId: string | null;
  /** The rein-connect machine this daemon owns, when known. */
  machineId: string | null;
  /** When the list was last saved from a live connection. */
  savedAt: number;
  /** The journal position the list and cursor were saved at. */
  cursor: number;
  /** The daemon run that issued the cursor (ADR-325); none when an older build saved it. */
  bootId?: string;
  threads: ThreadSummary[];
  threadSeqs: Record<ThreadId, number>;
  hosts: HostSummary[];
  localHostId: string | null;
  /** Threads with a saved log. */
  logIds: ThreadId[];
};

/** What a live connection hands the cache to save for its host. */
export type HostSnapshot = {
  hostKey: string;
  journalId: string | null;
  machineId: string | null;
  cursor: number;
  /** The daemon run that issued the cursor. */
  bootId?: string | undefined;
  threads: ThreadSummary[];
  threadSeqs: Record<ThreadId, number>;
  hosts: HostSummary[];
  localHostId: string | null;
};

type LogEntry = {
  bytes: number;
  usedAt: number;
  savedAt: number;
  /** The key of its row as an older build wrote it, until it has one of its own (`moveLogs`). */
  at?: string;
};

type HostRow = CacheRow & {
  journalId: string | null;
  machineId: string | null;
  savedAt: number;
  usedAt: number;
  cursor: number;
  bootId?: string | undefined;
  listBytes: number;
  logs: Record<ThreadId, LogEntry>;
  /** Which writing of the list this is: a cursor is only of its own list. */
  list?: string;
};

type ListRow = CacheRow & {
  threads: ThreadSummary[];
  threadSeqs: Record<ThreadId, number>;
  hosts: HostSummary[];
  localHostId: string | null;
};

type LogRow = CacheRow & { hostKey: string; threadId: ThreadId; log: SavedLog };

type TargetRow = CacheRow & { hostKey: string };

/** The id a host's daemon gives itself, from its `hello`; null when it has none. */
export function hostKeyFor(
  journalId: string | null,
  daemonMachineId: string | null,
): string | null {
  if (journalId) return `journal:${journalId}`;
  // An older daemon reports no journal id. A rein-connect machine id is still
  // the daemon's own identity, and a cursor past its head is refused
  // (`snapshot_required`), so a wiped journal cannot replay from a stale one.
  if (daemonMachineId) return `machine:${daemonMachineId}`;
  return null;
}

/**
 * What a host is saved under: the name its daemon gives itself, and whose it is
 * (`keptComputers.ts`). Two computers restored from one disk give the same name.
 */
export const savedKeyFor = (daemonKey: string, owner: string): string =>
  ownedHost(daemonKey, owner);

/** The daemon's part of {@link savedKeyFor}. */
export const daemonKeyOf = (hostKey: string): string => splitHost(hostKey).host;

const logKey = (hostKey: string, threadId: ThreadId) => `${hostKey}\u0000${threadId}`;
const logKeyIn = ({ key, logs }: HostRow, threadId: ThreadId) =>
  logs[threadId]?.at ?? logKey(key, threadId);

/** Whether an older build wrote it, which did not say whose the host is. */
const isUnowned = ({ hostKey }: TargetRow): boolean => splitHost(hostKey).owner === null;

type Drops = NonNullable<CacheChange["drop"]>;
/** Everything a saved host is made of. */
const rowsOf = (host: HostRow): Drops => [
  ...Object.keys(host.logs).map((id) => ({ store: "logs" as const, key: logKeyIn(host, id) })),
  { store: "lists", key: host.key },
  { store: "hosts", key: host.key },
];
const pointersIn = (rows: readonly CacheRow[]) =>
  rows.filter((row) => !isGeneration(row)) as TargetRow[];

const encoder = new TextEncoder();

/** The UTF-8 size of a value as JSON: what the budget counts. */
export function jsonBytes(value: unknown): number {
  return encoder.encode(JSON.stringify(value)).length;
}

/**
 * Built-in tools whose one-line summary is a file path or a search pattern,
 * matched on the whole name (`Read`, `grep`). A tool that only ends in one of
 * these (`mcp__notes__read`) is another tool: the daemon summarises it from
 * any field of its input, such as a query. Every other tool's summary can be
 * a command line (`bash`, `shell`, `powershell`), a URL, a query or any input
 * field, so it is not saved.
 */
const PATH_SUMMARY_TOOLS = new Set([
  "read",
  "write",
  "edit",
  "multiedit",
  "notebookedit",
  "grep",
  "glob",
  "ls",
]);

function keepsPathSummary(name: string): boolean {
  return PATH_SUMMARY_TOOLS.has(name.toLowerCase());
}

/**
 * An attachment as it is saved. `id` is empty: everything that fetches one goes
 * by it, and a saved copy never asks a computer for anything. An image's
 * content address is kept apart, only to find the bytes this device has
 * (`imageCache.ts`, ADR-297).
 */
export type SavedAttachment = Attachment & { deviceImage?: string };

/** The address to look for on this device, for an attachment shown from its saved copy. */
export function deviceImageOf(attachment: SavedAttachment): string | null {
  return attachment.id === "" ? (attachment.deviceImage ?? null) : null;
}

function protectAnswer(item: Extract<TurnItem, { kind: "approval" }>) {
  if (item.answers === undefined || item.questions?.length || item.publicAnswer === true)
    return item;
  // One of the choices that were on the card is no secret.
  const labels = new Set(item.options.map(({ label }) => label));
  if (item.answers.flat().every((answer) => labels.has(answer))) return item;
  return { ...item, publicAnswer: false, answers: [] };
}

/**
 * One transcript item as it is saved: credential-shaped text redacted, and a
 * tool call reduced to its name and status, plus the (redacted) path or
 * pattern of a file tool. Raw tool arguments, output and command lines are
 * never written to the device; the live transcript brings them back.
 */
function savedItem(item: TurnItem): TurnItem {
  switch (item.kind) {
    case "message":
      return {
        ...item,
        text: redactSecrets(item.text),
        streaming: false,
        attachments: item.attachments.map(
          (attachment): SavedAttachment => ({
            ...attachment,
            id: "",
            ...(attachment.id && attachment.mime.startsWith("image/")
              ? { deviceImage: attachment.id }
              : {}),
            name: redactSecrets(attachment.name),
            local_path: redactSecrets(attachment.local_path),
          }),
        ),
      };
    case "tool": {
      // An MCP App's arguments, result and private metadata never reach the
      // device's cache (ADR-094, ADR-149): the app comes back from the
      // computer's own journal when the thread loads again.
      const { mcp_app: _app, ...toolCall } = item.toolCall;
      return {
        ...item,
        toolCall: {
          ...toolCall,
          summary: keepsPathSummary(item.toolCall.name) ? redactSecrets(item.toolCall.summary) : "",
          input: null,
          output: null,
        },
      };
    }
    case "approval":
      item = protectAnswer(item);
      return {
        ...item,
        // A command approval's prompt is the command line (Codex, OpenCode's
        // shell, an ACP execute); a permission's can be any tool input. Both
        // keep only their kind, options and decision.
        prompt:
          item.approvalKind === "command" || item.approvalKind === "permission"
            ? ""
            : redactSecrets(item.prompt),
        options: item.options.map((option) => ({ ...option, label: redactSecrets(option.label) })),
        questions: (item.questions ?? []).map((question) => ({
          ...question,
          id: redactSecrets(question.id),
          header: question.header === null ? null : redactSecrets(question.header),
          question: redactSecrets(question.question),
          options: question.options.map((option) => ({
            // The opaque id (`q1.o1`) a pick answers with: without it a
            // masked label would answer as the literal "[redacted]".
            ...(option.id === undefined ? {} : { id: redactSecrets(option.id) }),
            label: redactSecrets(option.label),
            description: option.description === null ? null : redactSecrets(option.description),
          })),
        })),
        ...(item.answers === undefined
          ? {}
          : { answers: item.answers.map((answer) => answer.map(redactSecrets)) }),
      };
    case "system_notice":
      return { ...item, message: redactSecrets(item.message) };
    case "error":
      return {
        ...item,
        message: redactSecrets(item.message),
        hint: item.hint === null ? null : redactSecrets(item.hint),
      };
    case "delegated":
      return { ...item, task: redactSecrets(item.task) };
    case "native_subagent":
      // The prompt and report can quote anything; the saved copy keeps the
      // row (title, status, timing) and drops them.
      return {
        ...item,
        subagent: {
          ...item.subagent,
          title: redactSecrets(item.subagent.title),
          prompt: null,
          summary: null,
          activity: item.subagent.activity === null ? null : redactSecrets(item.subagent.activity),
        },
      };
    case "plan":
      return {
        ...item,
        entries: item.entries.map((entry) => ({ ...entry, content: redactSecrets(entry.content) })),
      };
    case "compaction":
      // The saved copy keeps the row (status, counts, trigger) and drops the
      // summary and checkpoint, which quote the conversation (ADR-245).
      return {
        ...item,
        record: {
          ...item.record,
          native_summary: null,
          checkpoint: null,
          error: item.record.error == null ? null : redactSecrets(item.record.error),
        },
      };
    case "secret_request":
      // A secret card (ADR-151) is saved as its label and state only: no
      // reason, link or fields, so the offline copy can never become a form.
      return {
        ...item,
        request: {
          request_id: item.request.request_id,
          label: redactSecrets(item.request.label),
          reason: "",
          fields: [],
          delivery: item.request.delivery,
          created_at: item.request.created_at,
          expires_at: item.request.expires_at,
        },
      };
    default:
      return item;
  }
}

function savedTurn(turn: StreamTurn): StreamTurn {
  savedTurnStats.redacted += 1;
  const changes = turn.changes && {
    ...turn.changes,
    note: turn.changes.note === null ? null : redactSecrets(turn.changes.note),
    files: turn.changes.files.map((file) => ({
      ...file,
      path: redactSecrets(file.path),
      before_etag: null,
      after_etag: null,
    })),
  };
  return { ...turn, items: turn.items.map(savedItem), changes };
}

/**
 * Each turn as saved, with its JSON size, by the turn's identity. The
 * projection is copy-on-write (ADR-114): a turn no event touched is the same
 * object, so a save while a reply streams redacts and sizes only the turn
 * that changed, not the whole transcript.
 */
const savedTurns = new WeakMap<StreamTurn, { turn: StreamTurn; bytes: number }>();

function savedTurnSized(turn: StreamTurn): { turn: StreamTurn; bytes: number } {
  let saved = savedTurns.get(turn);
  if (!saved) {
    const redacted = savedTurn(turn);
    saved = { turn: redacted, bytes: jsonBytes(redacted) };
    savedTurns.set(turn, saved);
  }
  return saved;
}

/**
 * Each summary as saved, with its JSON size, by identity: only rows that
 * changed are redacted and encoded again, so a save after one summary moved
 * encodes that one summary (t3code #19915), not the whole list.
 */
const savedSummaries = new WeakMap<ThreadSummary, { summary: ThreadSummary; bytes: number }>();

function savedSummarySized(summary: ThreadSummary): { summary: ThreadSummary; bytes: number } {
  let saved = savedSummaries.get(summary);
  if (!saved) {
    const redacted = savedSummary(summary);
    saved = { summary: redacted, bytes: jsonBytes(redacted) };
    savedSummaries.set(summary, saved);
  }
  return saved;
}

/** Turns redacted for a save so far; for tests. */
export const savedTurnStats = { redacted: 0 };

/**
 * A summary as it is saved: its title can be the first words of a prompt.
 * A suggested next prompt is a prediction nobody has accepted, so it lives
 * only in memory and is never saved on the device (ADR-143).
 */
export function savedSummary(summary: ThreadSummary): ThreadSummary {
  const { suggested_prompt: _unsaved, ...kept } = summary;
  return {
    ...kept,
    title: redactSecrets(summary.title),
    workspace_path: redactSecrets(summary.workspace_path),
    ...(summary.project_path === undefined
      ? {}
      : { project_path: redactSecrets(summary.project_path) }),
    ...(summary.branch === undefined ? {} : { branch: redactSecrets(summary.branch) }),
    // A task wait's label is the agent's own words; only what it waits on stays.
    ...(summary.waits === undefined
      ? {}
      : {
          waits: summary.waits.map((wait) =>
            wait.kind === "task" ? { ...wait, label: null } : wait,
          ),
        }),
    limit: summary.limit && {
      ...summary.limit,
      message: summary.limit.message === null ? null : redactSecrets(summary.limit.message),
    },
  };
}

/**
 * The part of a log worth saving, within `budget` bytes.
 *
 * Optimistic sends, approvals still in flight and waiting guest messages
 * belong to this session, so they are not saved, and every item goes through
 * {@link savedItem}. When the transcript is too big, the oldest turns go
 * first; a log whose newest turn alone does not fit is not saved.
 */
export function savedLogFrom(
  log: ThreadLog,
  budget = CACHE_LIMITS.logBytes,
): { log: SavedLog; bytes: number } | null {
  const approvals: SavedLog["approvals"] = {};
  for (const [id, approval] of Object.entries(log.approvals)) {
    approvals[id] = approval.status === "resolved" ? approval : { status: "pending" };
  }
  const base = {
    nextSeq: log.nextSeq,
    approvals,
    guestRequests: [],
    cutTurns: log.cutTurns,
  };
  const sized = log.turns.map(savedTurnSized);
  const turns = sized.map((entry) => entry.turn);
  // JSON joins array items with commas, so the whole size is the frame's
  // plus each turn's: the transcript is never stringified as one.
  const turnsBytes = (from: number) => {
    let total = Math.max(0, sized.length - from - 1);
    for (let index = from; index < sized.length; index += 1) total += sized[index]?.bytes ?? 0;
    return total;
  };
  // A log read from its newest turns (ADR-229) is already missing the
  // older ones, so it is saved as cut short: a reconnect reads it again from
  // the start (its newest turns, from a daemon that reads them first).
  const partial = log.earlier !== undefined;
  const whole = jsonBytes({ ...base, turns: [], truncated: partial }) + turnsBytes(0);
  if (whole <= budget) return { log: { ...base, turns, truncated: partial }, bytes: whole };

  // Keep the newest turns that fit.
  const fixed = jsonBytes({ ...base, turns: [], truncated: true });
  let total = fixed;
  let first = sized.length;
  while (first > 0) {
    const size = (sized[first - 1]?.bytes ?? 0) + (first === sized.length ? 0 : 1);
    if (total + size > budget) break;
    total += size;
    first -= 1;
  }
  if (first === sized.length) return null;
  return {
    log: { ...base, turns: turns.slice(first), truncated: true },
    bytes: fixed + turnsBytes(first),
  };
}

/** The newest `limit` summaries, most recently active first. */
function newestThreads(threads: ThreadSummary[], limit: number): ThreadSummary[] {
  return [...threads]
    .sort((left, right) => (right.last_activity ?? "").localeCompare(left.last_activity ?? ""))
    .slice(0, limit);
}

export class ThreadCache {
  /** Writes run one at a time, so an eviction never races the save it follows. */
  private queue: Promise<unknown> = Promise.resolve();
  /**
   * Told each host whose saved threads go, however they go, so what is kept
   * beside them goes too (`imageCache.ts`).
   */
  onHostGone: ((hostKey: string) => Promise<void>) | null = null;
  /**
   * Told the names of each computer that was forgotten, not only let go for its
   * age or for room: nothing may be written for them any more by an older pass.
   */
  onForgotten: ((names: readonly string[]) => Promise<void>) | null = null;
  /** Everything that is saved goes through it, so no tab writes over a forget. */
  private readonly fence: Fence;
  /** The targets this tab reached. Not the hosts: an older daemon's is named like a machine. */
  private readonly targetsReached = new Set<string>();
  /** The list this tab wrote last, by host ({@link HostRow.list}). */
  private readonly lists = new Map<string, string>();

  constructor(
    private readonly backend: CacheBackend,
    private readonly now: () => number = Date.now,
    private readonly limits: CacheLimits = CACHE_LIMITS,
  ) {
    this.fence = new Fence(backend, "targets");
  }

  private serial<T>(work: () => Promise<T>): Promise<T> {
    const run = async () => {
      await this.fence.open().catch(() => undefined);
      return work();
    };
    const next = this.queue.then(run, run);
    this.queue = next.catch(() => undefined);
    return next;
  }

  /**
   * A hello named the host `target` reached. Returns the pass every save for it
   * needs. The pointer is written now: whichever tab forgets the target then
   * knows its host, also before the first list is saved.
   */
  reach(target: string | null, hostKey: string): Pass {
    const names = target === null ? [hostKey] : [hostKey, target];
    return passOf((began) =>
      this.serial(async () => {
        const generations = await this.fence.take(names, began);
        if (target === null) return generations;
        this.targetsReached.add(target);
        const pointer = await this.backend.get<TargetRow>("targets", target);
        const { owner } = splitHost(hostKey);
        if (pointer && owner !== null && isUnowned(pointer)) await this.adopt(pointer, owner);
        if (pointer?.hostKey !== hostKey) {
          const row: TargetRow = { key: target, hostKey };
          await this.fence.write([{ store: "targets", row }], generations);
        }
        return generations;
      }),
    );
  }

  /**
   * The host `target` last reached, ready to render, or null when nothing
   * usable is saved. A host past its age limit is dropped here. `owner` says whose
   * the target is, and takes over what an older build saved without that.
   */
  loadTarget(target: string, owner?: string): Promise<SavedHost | null> {
    return this.serial(async () => {
      const pointer = await this.backend.get<TargetRow>("targets", target);
      if (!pointer) return null;
      const isOld = owner !== undefined && isUnowned(pointer);
      return this.readHost(isOld ? await this.adopt(pointer, owner) : pointer.hostKey);
    });
  }

  /**
   * Puts a host that an older build saved by the daemon's name alone under the owner
   * of the target that reached it, and returns its key there. It is that computer's
   * if no other one was reached under the name, and the daemon said nothing else
   * either. Else it can hold the threads of two computers. It is shown for neither,
   * and goes, as both still have their threads.
   *
   * A tab of the older build can still be open, and writes under that name for whichever
   * computer has it. So nothing is left there: the list moves at once, and the logs
   * right after it ({@link moveLogs}), as the first screen does not wait for them.
   */
  private async adopt({ key: target, hostKey }: TargetRow, owner: string): Promise<string> {
    const owned = savedKeyFor(hostKey, owner);
    await this.change(
      (hosts, pointers, read) => {
        const row = hosts.find(({ key }) => key === hostKey);
        const gone = row ? [row] : [];
        const targets = pointers.filter((pointer) => pointer.hostKey === hostKey);
        // Another tab was here first.
        if (!targets.some(({ key }) => key === target)) return {};
        const isOnlyOne =
          targets.length === 1 &&
          (!target.startsWith("machine:") ||
            !row?.machineId ||
            target === `machine:${row.machineId}`);
        if (!isOnlyOne) {
          return { gone, drop: targets.map(({ key }) => ({ store: "targets" as const, key })) };
        }
        const pointer: TargetRow = { key: target, hostKey: owned };
        const put: StoredRow[] = [{ store: "targets", row: pointer }];
        const [list] = read<ListRow>("lists");
        // What this build saved is newer than what the older one wrote again.
        if (!row || !list || hosts.some(({ key }) => key === owned)) return { put, gone };
        const logs = Object.fromEntries(
          Object.entries(row.logs).map(([id, entry]) => [id, { ...entry, at: logKeyIn(row, id) }]),
        );
        const host: HostRow = { ...row, key: owned, logs };
        const moved: ListRow = { ...list, key: owned };
        return {
          put: [...put, { store: "hosts", row: host }, { store: "lists", row: moved }],
          drop: [
            { store: "hosts", key: hostKey },
            { store: "lists", key: hostKey },
          ],
        };
      },
      [{ store: "lists", key: hostKey }],
    );
    void this.serial(() => this.moveLogs(owned)).catch(() => undefined);
    return owned;
  }

  /**
   * Gives the logs of a host that was taken over rows of their own. An older build that
   * wrote under the old name since then may have put another computer's there: none of
   * them is used then, and they go with its host ({@link adopt}).
   */
  private async moveLogs(hostKey: string): Promise<void> {
    const host = await this.backend.get<HostRow>("hosts", hostKey);
    const old = Object.values(host?.logs ?? {}).flatMap(({ at }) => at ?? []);
    if (old.length === 0) return;
    await this.change(
      (hosts, _pointers, read) => {
        const row = hosts.find(({ key }) => key === hostKey);
        if (!row) return {};
        const isShared = hosts.some(({ key }) => key === daemonKeyOf(hostKey));
        const found = new Map(read<LogRow>("logs").map((log) => [log.key, log]));
        const put: StoredRow[] = [];
        const logs: HostRow["logs"] = {};
        for (const [id, { at, ...entry }] of Object.entries(row.logs)) {
          const log = at !== undefined && !isShared ? found.get(at) : undefined;
          if (at !== undefined && !log) continue;
          logs[id] = entry;
          if (log) {
            const moved: LogRow = { ...log, key: logKey(hostKey, id), hostKey };
            put.push({ store: "logs", row: moved });
          }
        }
        const drop = isShared ? [] : old.map((key) => ({ store: "logs" as const, key }));
        return { put: [...put, { store: "hosts", row: { ...row, logs } as HostRow }], drop };
      },
      old.map((key) => ({ store: "logs", key })),
    );
  }

  /** A host by its own key, or null. */
  loadHost(hostKey: string): Promise<SavedHost | null> {
    return this.serial(() => this.readHost(hostKey));
  }

  private async readHost(hostKey: string): Promise<SavedHost | null> {
    const row = await this.backend.get<HostRow>("hosts", hostKey);
    if (!row) return null;
    if (this.isOld(row)) {
      // Asked again there: another tab may be using it by now.
      await this.change((hosts) => ({
        gone: hosts.filter((host) => host.key === hostKey && this.isOld(host)),
      }));
      return null;
    }
    const list = await this.backend.get<ListRow>("lists", hostKey);
    if (!list) return null;
    // The app was closed before they had rows of their own.
    if (Object.values(row.logs).some(({ at }) => at !== undefined)) {
      void this.serial(() => this.moveLogs(hostKey)).catch(() => undefined);
    }
    return {
      hostKey,
      journalId: row.journalId,
      machineId: row.machineId,
      savedAt: row.savedAt,
      cursor: row.cursor,
      ...(row.bootId ? { bootId: row.bootId } : {}),
      threads: list.threads,
      threadSeqs: list.threadSeqs,
      hosts: list.hosts,
      localHostId: list.localHostId,
      logIds: Object.keys(row.logs),
    };
  }

  /** One thread's saved log, or null. Reading it counts as a use. */
  loadLog(hostKey: string, threadId: ThreadId): Promise<SavedLog | null> {
    return this.serial(async () => {
      const host = await this.backend.get<HostRow>("hosts", hostKey);
      const entry = host?.logs[threadId];
      if (!host || !entry) return null;
      const old = this.isOld(entry);
      const saved = old ? undefined : await this.readLog(host, threadId);
      if (!old && !saved) return null;
      // On the row as it is now: another tab may have saved, or forgotten, meanwhile.
      await this.change((hosts) => {
        const row = hosts.find(({ key }) => key === hostKey);
        const now = row?.logs[threadId];
        if (!row || !now) return {};
        const { [threadId]: _gone, ...others } = row.logs;
        if (!old) {
          const logs = { ...others, [threadId]: { ...now, usedAt: this.now() } };
          return { put: [{ store: "hosts", row: { ...row, logs } }] };
        }
        if (!this.isOld(now)) return {};
        return {
          put: [{ store: "hosts", row: { ...row, logs: others } }],
          drop: [{ store: "logs", key: logKeyIn(row, threadId) }],
        };
      });
      if (!saved) return null;
      // Old cache rows predate private cards and the journal marker.
      const turns = saved.log.turns.map((turn) => ({
        ...turn,
        items: turn.items.map((item) => (item.kind === "approval" ? protectAnswer(item) : item)),
      }));
      return { ...saved.log, turns };
    });
  }

  /**
   * One log of a host. One that is still under the name an older build gave it is only
   * this host's while no tab of such a build has saved a host there again, which the
   * transaction that reads it says: moving it can have failed ({@link moveLogs}).
   */
  private async readLog(host: HostRow, threadId: ThreadId): Promise<LogRow | undefined> {
    const at = host.logs[threadId]?.at;
    if (at === undefined) return this.backend.get<LogRow>("logs", logKey(host.key, threadId));
    const found: { log?: LogRow | undefined } = {};
    await this.change(
      (hosts, _pointers, read) => {
        const isShared = hosts.some(({ key }) => key === daemonKeyOf(host.key));
        if (!isShared) found.log = read<LogRow>("logs").find(({ key }) => key === at);
        return {};
      },
      [{ store: "logs", key: at }],
    );
    return found.log;
  }

  private isOld({ savedAt, usedAt }: { savedAt: number; usedAt: number }): boolean {
    return this.now() - Math.max(savedAt, usedAt) > this.limits.maxAgeMs;
  }

  /**
   * Changes saved hosts by what is saved in that very transaction, `gone` ones
   * with their logs and lists. No tab writes in between, so nothing it saved is
   * lost or left behind. What is kept beside a host that went goes after it.
   */
  private async change(
    decide: (
      hosts: readonly HostRow[],
      pointers: readonly TargetRow[],
      read: ReadRows,
    ) => CacheChange & { gone?: readonly HostRow[] },
    rows: readonly RowName[] = [],
  ): Promise<void> {
    let gone: readonly HostRow[] = [];
    await this.backend.change(
      "targets",
      (all, read) => {
        const {
          put = [],
          drop = [],
          ...rest
        } = decide(read<HostRow>("hosts"), pointersIn(all), read);
        gone = rest.gone ?? [];
        const going = [...drop, ...gone.flatMap(rowsOf)];
        return put.length + going.length > 0 ? { put, drop: going } : null;
      },
      ["hosts"],
      rows,
    );
    for (const { key } of gone) await this.onHostGone?.(key);
  }

  /**
   * Saves what `make` turns a host's row, as it is now, into. False when the
   * computer was forgotten since the pass that gave `generations`.
   */
  private save(
    hostKey: string,
    generations: Generations,
    make: (host: HostRow | undefined) => CacheChange,
  ): Promise<boolean> {
    return this.backend.change(
      "targets",
      (rows, read) =>
        allows(rows, generations)
          ? make(read<HostRow>("hosts").find(({ key }) => key === hostKey))
          : null,
      ["hosts"],
    );
  }

  /**
   * Saves a host's thread list and cursor, and points `target` at it. False
   * when the computer was forgotten since `pass` was taken ({@link reach}).
   */
  saveHost(
    target: string | null,
    snapshot: HostSnapshot,
    pass: Pass = this.reach(target, snapshot.hostKey),
  ): Promise<boolean> {
    return this.withPass(pass, async (generations) => {
      const { list, bytes: listBytes } = this.listWithin(snapshot);
      const now = this.now();
      const pointer: TargetRow | null = target ? { key: target, hostKey: snapshot.hostKey } : null;
      const written = Math.random().toString(36).slice(2);
      const wrote = await this.save(snapshot.hostKey, generations, (existing) => {
        const host: HostRow = {
          key: snapshot.hostKey,
          journalId: snapshot.journalId,
          machineId: snapshot.machineId ?? existing?.machineId ?? null,
          savedAt: now,
          usedAt: now,
          cursor: snapshot.cursor,
          bootId: snapshot.bootId,
          listBytes,
          logs: existing?.logs ?? {},
          list: written,
        };
        return {
          put: [
            { store: "lists", row: list },
            { store: "hosts", row: host },
            ...(pointer ? [{ store: "targets" as const, row: pointer }] : []),
          ],
        };
      });
      if (!wrote) return false;
      this.lists.set(snapshot.hostKey, written);
      await this.evict();
      return true;
    });
  }

  /** Runs a save once its pass is known. Before its turn: the pass may need one of its own. */
  private async withPass(
    pass: Pass,
    save: (generations: Generations) => Promise<boolean>,
  ): Promise<boolean> {
    const generations = await pass();
    return this.serial(() => save(generations));
  }

  /**
   * Moves a saved host's cursor on when its list did not change: only the
   * small host row is written, never the list again. Not where another tab wrote
   * its own list since, which may be older: what it lacks would never come.
   */
  saveCursor(
    hostKey: string,
    cursor: number,
    pass: Pass = this.reach(null, hostKey),
    bootId?: string,
  ): Promise<boolean> {
    return this.withPass(pass, (generations) =>
      this.save(hostKey, generations, (row) => {
        if (!row || row.list !== this.lists.get(hostKey)) return {};
        const now = this.now();
        const host: HostRow = { ...row, cursor, bootId, savedAt: now, usedAt: now };
        return { put: [{ store: "hosts", row: host }] };
      }),
    );
  }

  /**
   * Saves opened threads' logs for a host already saved with {@link saveHost}.
   * A log that no longer fits its budget is removed rather than kept stale.
   */
  saveLogs(
    hostKey: string,
    logs: ReadonlyArray<{ threadId: ThreadId; log: ThreadLog }>,
    pass: Pass = this.reach(null, hostKey),
  ): Promise<boolean> {
    return this.withPass(pass, async (generations) => {
      const now = this.now();
      const entries: HostRow["logs"] = {};
      const rows: LogRow[] = [];
      const gone: ThreadId[] = [];
      for (const { threadId, log } of logs) {
        const saved = savedLogFrom(log, this.limits.logBytes);
        if (!saved) {
          gone.push(threadId);
          continue;
        }
        rows.push({ key: logKey(hostKey, threadId), hostKey, threadId, log: saved.log });
        entries[threadId] = { bytes: saved.bytes, savedAt: now, usedAt: now };
      }
      const wrote = await this.save(hostKey, generations, (row) => {
        if (!row) return {};
        const kept = Object.fromEntries(
          Object.entries(row.logs).filter(([threadId]) => !gone.includes(threadId)),
        );
        const host: HostRow = { ...row, logs: { ...kept, ...entries } };
        return {
          put: [
            ...rows.map((each) => ({ store: "logs" as const, row: each })),
            { store: "hosts", row: host },
          ],
          drop: [
            ...gone.map((threadId) => ({ store: "logs" as const, key: logKeyIn(row, threadId) })),
            // An older build's rows that these take the place of.
            ...rows.flatMap(({ threadId }) => {
              const at = row.logs[threadId]?.at;
              return at ? [{ store: "logs" as const, key: at }] : [];
            }),
          ],
        };
      });
      if (!wrote) return false;
      await this.evict();
      return true;
    });
  }

  /** Drops every saved log of a host, whose computer no longer has what they hold. */
  dropLogs(hostKey: string, pass: Pass): Promise<boolean> {
    return this.withPass(pass, (generations) =>
      this.save(hostKey, generations, (row) => {
        if (!row) return {};
        return {
          put: [{ store: "hosts", row: { ...row, logs: {} } as HostRow }],
          drop: Object.keys(row.logs).map((id) => ({
            store: "logs" as const,
            key: logKeyIn(row, id),
          })),
        };
      }),
    );
  }

  /**
   * The list as saved: the most recently active summaries, at most
   * `listThreads` of them and within `listBytes`, with their sequences, and
   * its JSON size. The size is the frame's plus each summary's remembered
   * size: the list itself is never stringified.
   */
  private listWithin(snapshot: HostSnapshot): { list: ListRow; bytes: number } {
    let sized = newestThreads(snapshot.threads, this.limits.listThreads).map(savedSummarySized);
    // How each host was reached and how fast says nothing offline.
    const hosts = snapshot.hosts.map((host) => ({ ...host, latency_ms: null, path: null }));
    const build = (kept: typeof sized): { list: ListRow; bytes: number } => {
      const ids = new Set(kept.map((entry) => entry.summary.thread_id));
      const threadSeqs: Record<ThreadId, number> = {};
      for (const [id, seq] of Object.entries(snapshot.threadSeqs)) {
        if (ids.has(id)) threadSeqs[id] = seq;
      }
      const frame: ListRow = {
        key: snapshot.hostKey,
        threads: [],
        threadSeqs,
        hosts,
        localHostId: snapshot.localHostId,
      };
      // JSON joins array items with commas: an empty list's frame, each
      // summary, and one comma between each two.
      let bytes = jsonBytes(frame) + Math.max(0, kept.length - 1);
      for (const entry of kept) bytes += entry.bytes;
      return { list: { ...frame, threads: kept.map((entry) => entry.summary) }, bytes };
    };
    let built = build(sized);
    while (built.bytes > this.limits.listBytes && sized.length > 0) {
      // Shrink in proportion to the overshoot, at least one summary a pass.
      const keep = Math.min(
        sized.length - 1,
        Math.floor((sized.length * this.limits.listBytes) / built.bytes),
      );
      sized = sized.slice(0, Math.max(0, keep));
      built = build(sized);
    }
    return built;
  }

  /** The hosts with something saved. */
  hostKeys(): Promise<string[]> {
    return this.serial(async () =>
      (await this.backend.getAll<HostRow>("hosts")).map((row) => row.key),
    );
  }

  /**
   * Forgets one host and every target that points at it. So goes what an older build
   * saved under the daemon's name alone, unless another computer was reached by that.
   */
  clearHost(hostKey: string, at = Date.now()): Promise<void> {
    return this.serial(async () => {
      const old = daemonKeyOf(hostKey);
      await this.forget(
        (pointers) => (pointers.some((row) => row.hostKey === old) ? [hostKey] : [hostKey, old]),
        at,
      );
    });
  }

  /**
   * Forgets `target` and the host it points at, in every tab. Returns all the
   * names that went: a host can be named like a target.
   */
  clearTarget(target: string, at = Date.now()): Promise<string[]> {
    return this.serial(() =>
      this.forget(
        (pointers) => [
          ...this.fence.namesWith(target),
          ...pointers.filter(({ key }) => key === target).map(({ hostKey }) => hostKey),
        ],
        at,
      ),
    );
  }

  /**
   * Forgets the targets and hosts `pick` names of the pointers, and whatever
   * points at such a host. What was saved goes in the transaction that ends the
   * passes: what a tab saves from then on is by a new one, and stays.
   */
  private async forget(
    pick: (pointers: readonly TargetRow[]) => string[],
    at: number,
    asked?: Generations,
  ): Promise<string[]> {
    let names: string[] = [];
    await this.fence.forget(
      (rows, read) => {
        const pointers = pointersIn(rows);
        names = [...new Set(pick(pointers))];
        const going = pointers.filter(
          ({ key, hostKey }) => names.includes(key) || names.includes(hostKey),
        );
        const hosts = read<HostRow>("hosts").filter(({ key }) => names.includes(key));
        const drop: Drops = [
          ...going.map(({ key }) => ({ store: "targets" as const, key })),
          ...hosts.flatMap(rowsOf),
        ];
        return { names, drop };
      },
      { at, also: ["hosts"], ...(asked ? { asked } : {}) },
    );
    for (const name of names) this.targetsReached.delete(name);
    if (names.length > 0) await this.onForgotten?.(names);
    return names;
  }

  /**
   * Forgets what was reached through a rein-connect machine (`machine:<id>`)
   * that is not in `keep`: a machine that left the account takes its saved
   * threads with it. Only those targets count. A host's own `machineId` is the
   * account its daemon is signed in to, which for a direct pairing or a daemon
   * reached by address can be another account entirely; such hosts keep their
   * own forget paths and the age and size limits. A host another target still
   * points at stays. `asked` is the {@link account} the list was asked of: an
   * answer that comes after a sign-out, in any tab, deletes nothing.
   */
  async keepMachines(keep: ReadonlySet<string>, asked?: Pass): Promise<void> {
    const leaves = (target: string) =>
      target.startsWith("machine:") && !keep.has(target.slice("machine:".length));
    const at = Date.now();
    // In its place in the queue at once: a save asked for right after this comes
    // after it, and is refused.
    return this.serial(async () => {
      const account = await asked?.();
      await this.forget(
        (pointers) => {
          const leaving = [
            ...pointers.map(({ key }) => key),
            // Reached by this tab and forgotten by another one already.
            ...this.targetsReached,
          ].filter(leaves);
          const staying = new Set(
            pointers.filter(({ key }) => !leaves(key)).map(({ hostKey }) => hostKey),
          );
          const reached = leaving.flatMap((target) => [
            target,
            ...this.fence.namesWith(target),
            ...pointers.filter(({ key }) => key === target).map(({ hostKey }) => hostKey),
          ]);
          return reached.filter((name) => !staying.has(name));
        },
        at,
        account,
      );
    });
  }

  /**
   * Deletes what was reached through the targets `leaves` picks, asked when the
   * deletion runs. A host another target still points at stays. Nobody forgot
   * these computers, so no generation is named: they are saved again as soon as
   * they are used again.
   */
  leaveTargets(leaves: (target: string) => boolean): Promise<void> {
    return this.serial(() =>
      this.change((hosts, pointers) => {
        const leaving = pointers.filter(({ key }) => leaves(key));
        const staying = new Set(
          pointers.filter((pointer) => !leaving.includes(pointer)).map(({ hostKey }) => hostKey),
        );
        const isGoing = (key: string) =>
          !staying.has(key) && leaving.some(({ hostKey }) => hostKey === key);
        return {
          gone: hosts.filter(({ key }) => isGoing(key)),
          drop: leaving.map(({ key }) => ({ store: "targets", key })),
        };
      }),
    );
  }

  /**
   * The account as it is now, for what is asked of it and answered later
   * ({@link keepMachines}). Beside the queue, since a step in it waits for this.
   */
  account(): Pass {
    return passOf((began) => this.fence.take([], began));
  }

  /**
   * Forgets everything saved, whichever tab saved it, and refuses what other tabs
   * still write. The images are forgotten beside it, all of them (`instance.ts`).
   */
  clearAll(at = Date.now()): Promise<void> {
    return this.serial(() => this.fence.reset(at));
  }

  /**
   * Applies the limits: expired hosts and logs, the per-host log count, then
   * the total size, least recently used log first.
   */
  private evict(): Promise<void> {
    return this.change((hosts, pointers) => {
      const gone = hosts.filter((row) => this.isOld(row));
      const live = hosts.filter((row) => !gone.includes(row));
      const drop: { store: "logs" | "targets"; key: string }[] = [];
      const smaller = new Set<HostRow>();
      const dropLog = (row: HostRow, threadId: ThreadId) => {
        drop.push({ store: "logs", key: logKeyIn(row, threadId) });
        delete row.logs[threadId];
        smaller.add(row);
      };

      const candidates: Array<{ row: HostRow; threadId: ThreadId; entry: LogEntry }> = [];
      for (const row of live) {
        const kept = Object.entries(row.logs)
          .filter(([, entry]) => !this.isOld(entry))
          .sort(([, left], [, right]) => right.usedAt - left.usedAt)
          .slice(0, this.limits.logsPerHost);
        const keepIds = new Set(kept.map(([threadId]) => threadId));
        for (const threadId of Object.keys(row.logs)) {
          if (!keepIds.has(threadId)) dropLog(row, threadId);
        }
        for (const [threadId, entry] of kept) candidates.push({ row, threadId, entry });
      }

      let total =
        live.reduce((sum, row) => sum + row.listBytes, 0) +
        candidates.reduce((sum, candidate) => sum + candidate.entry.bytes, 0);
      candidates.sort((left, right) => left.entry.usedAt - right.entry.usedAt);
      for (const { row, threadId, entry } of candidates) {
        if (total <= this.limits.totalBytes) break;
        dropLog(row, threadId);
        total -= entry.bytes;
      }
      // Lists alone are still over: whole hosts go, least recently used first.
      // The most recently used one stays; its list is already within listBytes.
      for (const row of [...live].sort((left, right) => left.usedAt - right.usedAt).slice(0, -1)) {
        if (total <= this.limits.totalBytes) break;
        gone.push(row);
        total -= row.listBytes;
      }

      for (const { key, hostKey } of pointers) {
        if (gone.some((row) => row.key === hostKey)) drop.push({ store: "targets", key });
      }
      const put = [...smaller]
        .filter((row) => !gone.includes(row))
        .map((row) => ({ store: "hosts" as const, row }));
      return { gone, put, drop };
    });
  }
}
