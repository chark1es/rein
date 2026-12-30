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

import type { StreamTurn, ThreadLog, TurnItem } from "../projection";
import type { CacheBackend, CacheRow } from "./backend";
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
  threads: ThreadSummary[];
  threadSeqs: Record<ThreadId, number>;
  hosts: HostSummary[];
  localHostId: string | null;
};

type LogEntry = { bytes: number; usedAt: number; savedAt: number };

type HostRow = CacheRow & {
  journalId: string | null;
  machineId: string | null;
  savedAt: number;
  usedAt: number;
  cursor: number;
  listBytes: number;
  logs: Record<ThreadId, LogEntry>;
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

const logKey = (hostKey: string, threadId: ThreadId) => `${hostKey}\u0000${threadId}`;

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
    return passOf(() =>
      this.serial(async () => {
        const generations = await this.fence.take(names);
        if (target === null) return generations;
        this.targetsReached.add(target);
        const pointer = await this.backend.get<TargetRow>("targets", target);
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
   * usable is saved. A host past its age limit is dropped here.
   */
  loadTarget(target: string): Promise<SavedHost | null> {
    return this.serial(async () => {
      const pointer = await this.backend.get<TargetRow>("targets", target);
      if (!pointer) return null;
      return this.readHost(pointer.hostKey);
    });
  }

  /** A host by its own key, or null. */
  loadHost(hostKey: string): Promise<SavedHost | null> {
    return this.serial(() => this.readHost(hostKey));
  }

  private async readHost(hostKey: string): Promise<SavedHost | null> {
    const row = await this.backend.get<HostRow>("hosts", hostKey);
    if (!row) return null;
    if (this.now() - Math.max(row.savedAt, row.usedAt) > this.limits.maxAgeMs) {
      await this.dropHost(row);
      return null;
    }
    const list = await this.backend.get<ListRow>("lists", hostKey);
    if (!list) return null;
    return {
      hostKey,
      journalId: row.journalId,
      machineId: row.machineId,
      savedAt: row.savedAt,
      cursor: row.cursor,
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
      const row = await this.backend.get<HostRow>("hosts", hostKey);
      const entry = row?.logs[threadId];
      if (!row || !entry) return null;
      if (this.now() - Math.max(entry.savedAt, entry.usedAt) > this.limits.maxAgeMs) {
        await this.backend.delete("logs", logKey(hostKey, threadId));
        const { [threadId]: _gone, ...logs } = row.logs;
        await this.writeHost({ ...row, logs });
        return null;
      }
      const saved = await this.backend.get<LogRow>("logs", logKey(hostKey, threadId));
      if (!saved) return null;
      await this.writeHost({
        ...row,
        logs: { ...row.logs, [threadId]: { ...entry, usedAt: this.now() } },
      });
      return saved.log;
    });
  }

  /** Changes the row of a host that is still saved: a use, or logs that went. */
  private writeHost(row: HostRow): Promise<boolean> {
    return this.backend.change("hosts", (hosts) =>
      hosts.some(({ key }) => key === row.key) ? { put: [{ store: "hosts", row }] } : null,
    );
  }

  /** Whether a save by `pass` could land now. */
  private async stands(pass: Pass): Promise<boolean> {
    return allows(await this.backend.getAll("targets"), await pass());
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
      const existing = await this.backend.get<HostRow>("hosts", snapshot.hostKey);
      const now = this.now();
      const host: HostRow = {
        key: snapshot.hostKey,
        journalId: snapshot.journalId,
        machineId: snapshot.machineId ?? existing?.machineId ?? null,
        savedAt: now,
        usedAt: now,
        cursor: snapshot.cursor,
        listBytes,
        logs: existing?.logs ?? {},
      };
      const pointer: TargetRow | null = target ? { key: target, hostKey: snapshot.hostKey } : null;
      const wrote = await this.fence.write(
        [
          { store: "lists", row: list },
          { store: "hosts", row: host },
          ...(pointer ? [{ store: "targets" as const, row: pointer }] : []),
        ],
        generations,
      );
      if (wrote) await this.evict();
      return wrote;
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
   * small host row is written, never the list again.
   */
  saveCursor(
    hostKey: string,
    cursor: number,
    pass: Pass = this.reach(null, hostKey),
  ): Promise<boolean> {
    return this.withPass(pass, async (generations) => {
      const row = await this.backend.get<HostRow>("hosts", hostKey);
      if (!row) return this.stands(pass);
      const now = this.now();
      const host: HostRow = { ...row, cursor, savedAt: now, usedAt: now };
      return this.fence.write([{ store: "hosts", row: host }], generations);
    });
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
      const row = await this.backend.get<HostRow>("hosts", hostKey);
      if (!row) return this.stands(pass);
      const now = this.now();
      const entries = { ...row.logs };
      const rows: LogRow[] = [];
      const gone: string[] = [];
      for (const { threadId, log } of logs) {
        const saved = savedLogFrom(log, this.limits.logBytes);
        if (!saved) {
          delete entries[threadId];
          gone.push(logKey(hostKey, threadId));
          continue;
        }
        rows.push({ key: logKey(hostKey, threadId), hostKey, threadId, log: saved.log });
        entries[threadId] = { bytes: saved.bytes, savedAt: now, usedAt: now };
      }
      const host: HostRow = { ...row, logs: entries };
      const wrote = await this.fence.write(
        [
          ...rows.map((each) => ({ store: "logs" as const, row: each })),
          { store: "hosts", row: host },
        ],
        generations,
      );
      if (!wrote) return false;
      for (const key of gone) await this.backend.delete("logs", key);
      await this.evict();
      return true;
    });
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

  /** Forgets one host and every target that points at it. */
  clearHost(hostKey: string): Promise<void> {
    return this.serial(async () => {
      await this.forget(() => [hostKey]);
    });
  }

  /**
   * Forgets `target` and the host it points at, in every tab. Returns all the
   * names that went: a host can be named like a target.
   */
  clearTarget(target: string): Promise<string[]> {
    return this.serial(() =>
      this.forget((pointers) => [
        ...this.fence.namesWith(target),
        ...pointers.filter(({ key }) => key === target).map(({ hostKey }) => hostKey),
      ]),
    );
  }

  /**
   * Forgets the targets and hosts `pick` names of the pointers, and whatever
   * points at such a host.
   */
  private async forget(
    pick: (pointers: readonly TargetRow[]) => string[],
    asked?: Generations,
  ): Promise<string[]> {
    let names: string[] = [];
    await this.fence.forget((rows) => {
      const pointers = rows.filter((row) => !isGeneration(row)) as TargetRow[];
      names = [...new Set(pick(pointers))];
      const going = pointers.filter(
        ({ key, hostKey }) => names.includes(key) || names.includes(hostKey),
      );
      return { names, drop: going.map(({ key }) => ({ store: "targets", key })) };
    }, asked);
    if (names.length === 0) return [];
    for (const name of names) this.targetsReached.delete(name);
    await this.onForgotten?.(names);
    for (const name of names) {
      const row = await this.backend.get<HostRow>("hosts", name);
      if (row) await this.dropHost(row);
    }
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
    // In its place in the queue at once: a save asked for right after this comes
    // after it, and is refused.
    return this.serial(async () => {
      const account = await asked?.();
      await this.forget((pointers) => {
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
      }, account);
    });
  }

  /**
   * Deletes what was reached through the targets `leaves` picks, asked when the
   * deletion runs. A host another target still points at stays. Nobody forgot
   * these computers, so no generation is named: they are saved again as soon as
   * they are used again.
   */
  leaveTargets(leaves: (target: string) => boolean): Promise<void> {
    return this.serial(async () => {
      const pointers = await this.targets();
      const staying = new Set(
        pointers.filter(({ key }) => !leaves(key)).map(({ hostKey }) => hostKey),
      );
      for (const { key, hostKey } of pointers.filter(({ key }) => leaves(key))) {
        const row = staying.has(hostKey)
          ? undefined
          : await this.backend.get<HostRow>("hosts", hostKey);
        if (row) await this.dropHost(row);
        await this.backend.delete("targets", key);
      }
    });
  }

  /**
   * The account as it is now, for what is asked of it and answered later
   * ({@link keepMachines}). Beside the queue, since a step in it waits for this.
   */
  account(): Pass {
    return passOf(() => this.fence.take([]));
  }

  /** Forgets everything saved, whichever tab saved it, and refuses what other tabs still write. */
  clearAll(): Promise<void> {
    return this.serial(async () => {
      const hosts = await this.backend.getAll<HostRow>("hosts").catch(() => []);
      await this.fence.reset();
      for (const { key } of hosts) await this.onHostGone?.(key);
    });
  }

  private async targets(): Promise<TargetRow[]> {
    const rows = await this.backend.getAll<TargetRow>("targets");
    return rows.filter((row) => !isGeneration(row));
  }

  private async dropHost(row: HostRow): Promise<void> {
    await this.onHostGone?.(row.key);
    for (const threadId of Object.keys(row.logs)) {
      await this.backend.delete("logs", logKey(row.key, threadId));
    }
    await this.backend.delete("lists", row.key);
    await this.backend.delete("hosts", row.key);
  }

  private async dropTargets(match: (pointer: TargetRow) => boolean): Promise<void> {
    for (const pointer of await this.targets()) {
      if (match(pointer)) await this.backend.delete("targets", pointer.key);
    }
  }

  /**
   * Applies the limits: expired hosts and logs, the per-host log count, then
   * the total size, least recently used log first.
   */
  private async evict(): Promise<void> {
    const now = this.now();
    const rows = await this.backend.getAll<HostRow>("hosts");
    const live: HostRow[] = [];
    for (const row of rows) {
      if (now - Math.max(row.savedAt, row.usedAt) > this.limits.maxAgeMs) {
        await this.dropHost(row);
        await this.dropTargets((pointer) => pointer.hostKey === row.key);
      } else {
        live.push(row);
      }
    }

    const candidates: Array<{ row: HostRow; threadId: ThreadId; entry: LogEntry }> = [];
    for (const row of live) {
      const kept = Object.entries(row.logs)
        .filter(([, entry]) => now - Math.max(entry.savedAt, entry.usedAt) <= this.limits.maxAgeMs)
        .sort(([, left], [, right]) => right.usedAt - left.usedAt);
      const keep = kept.slice(0, this.limits.logsPerHost);
      const keepIds = new Set(keep.map(([threadId]) => threadId));
      const dropped = Object.keys(row.logs).filter((threadId) => !keepIds.has(threadId));
      if (dropped.length > 0) {
        for (const threadId of dropped) {
          await this.backend.delete("logs", logKey(row.key, threadId));
          delete row.logs[threadId];
        }
        await this.writeHost(row);
      }
      for (const [threadId, entry] of keep) candidates.push({ row, threadId, entry });
    }

    let total =
      live.reduce((sum, row) => sum + row.listBytes, 0) +
      candidates.reduce((sum, candidate) => sum + candidate.entry.bytes, 0);
    if (total <= this.limits.totalBytes) return;
    candidates.sort((left, right) => left.entry.usedAt - right.entry.usedAt);
    const touched = new Set<HostRow>();
    for (const candidate of candidates) {
      if (total <= this.limits.totalBytes) break;
      await this.backend.delete("logs", logKey(candidate.row.key, candidate.threadId));
      delete candidate.row.logs[candidate.threadId];
      touched.add(candidate.row);
      total -= candidate.entry.bytes;
    }
    for (const row of touched) await this.writeHost(row);
    if (total <= this.limits.totalBytes) return;

    // Lists alone are still over: whole hosts go, least recently used first.
    // The most recently used one stays; its list is already within listBytes.
    const hosts = [...live].sort((left, right) => left.usedAt - right.usedAt);
    for (const row of hosts.slice(0, -1)) {
      if (total <= this.limits.totalBytes) break;
      const logBytes = Object.values(row.logs).reduce((sum, entry) => sum + entry.bytes, 0);
      await this.dropHost(row);
      await this.dropTargets((pointer) => pointer.hostKey === row.key);
      total -= row.listBytes + logBytes;
    }
  }
}
