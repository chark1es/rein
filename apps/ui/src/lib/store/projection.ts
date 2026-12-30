import type {
  AgentState,
  ApprovalDecision,
  ApprovalKind,
  ApprovalOption,
  ApprovalQuestion,
  Attachment,
  CompactionRecord,
  Event,
  FsTurnChanges,
  GuestRequest,
  HarnessKind,
  HostId,
  MessageRole,
  NativeSubagent,
  PlanStep,
  SecretRequest,
  SecretRequestStatus,
  SubagentId,
  SubagentState,
  ToolCall,
  TurnId,
  TurnStatus,
  Usage,
} from "@/gen";
import { questionAnswers } from "@/lib/questionAnswers";

export type TurnStatusOrRunning = TurnStatus | "running";

export type MessageItem = {
  kind: "message";
  itemId: string;
  role: MessageRole;
  text: string;
  attachments: Attachment[];
  streaming: boolean;
};

export type ToolItem = {
  kind: "tool";
  itemId: string;
  toolCall: ToolCall;
};

export type ApprovalItem = {
  kind: "approval";
  itemId: string;
  approvalId: string;
  approvalKind: ApprovalKind;
  prompt: string;
  options: ApprovalOption[];
  /** The questions themselves, when the agent asked structured ones (ADR-156). */
  questions?: ApprovalQuestion[];
  /** The rein subagent that asks, when one does (its hand is mirrored here). */
  subagentId?: SubagentId | null;
  /** The harness's own subagent that asks, by its task id (ADR-155). */
  nativeSubagent?: string | null;
  /**
   * What an answered question was answered with, as the person read it: one
   * list for each question (ADR-315). Never the raw answer.
   */
  answers?: string[][];
  /** Old unstructured answers could include a private Codex question. */
  publicAnswer?: boolean;
};

export type LimitItem = {
  kind: "limit";
  itemId: string;
  resetAt: string | null;
  autoResume: boolean;
};

export type SystemNoticeItem = {
  kind: "system_notice";
  itemId: string;
  message: string;
};

export type ErrorItem = {
  kind: "error";
  itemId: string;
  message: string;
  hint: string | null;
  retryable: boolean;
};

export type DelegatedItem = {
  kind: "delegated";
  itemId: string;
  subagentId: SubagentId;
  threadId: string | null;
  task: string;
  harness: HarnessKind;
  host: HostId;
  model: string;
  state: SubagentState;
  agentState: AgentState;
};

/**
 * A subagent the thread's harness ran by itself (Claude's `Agent` tool),
 * kept in the turn it started in (ADR-155). Each update replaces the view.
 */
export type NativeSubagentItem = {
  kind: "native_subagent";
  itemId: string;
  subagent: NativeSubagent;
};

export type PlanItem = {
  kind: "plan";
  itemId: string;
  /** Every step, in the agent's order; a new plan replaces the whole list. */
  entries: PlanStep[];
};

/** A quiet line where one provider stopped and the next began. */
export type HarnessSwitchItem = {
  kind: "harness_switch";
  itemId: string;
  from: HarnessKind;
  to: HarnessKind;
};

/** A quiet line where the thread moved to another project's folder (ADR-112). */
export type ThreadMovedItem = {
  kind: "thread_moved";
  itemId: string;
  from: string;
  to: string;
};

/** A private card an agent opened for a secret (ADR-151); never a value. */
export type SecretRequestItem = {
  kind: "secret_request";
  itemId: string;
  request: SecretRequest;
  status: SecretRequestStatus;
};

/**
 * One compaction of the conversation (ADR-245): the harness's own, or a
 * fresh session rein started with the checkpoint. Each update replaces the
 * record whole.
 */
export type CompactionItem = {
  kind: "compaction";
  itemId: string;
  record: CompactionRecord;
};

export type TurnItem =
  | CompactionItem
  | ThreadMovedItem
  | MessageItem
  | ToolItem
  | ApprovalItem
  | LimitItem
  | SystemNoticeItem
  | ErrorItem
  | DelegatedItem
  | NativeSubagentItem
  | PlanItem
  | HarnessSwitchItem
  | SecretRequestItem;

export type StreamTurn = {
  id: TurnId;
  startedAt: string;
  status: TurnStatusOrRunning;
  items: TurnItem[];
  usage: Usage | null;
  /** Files this turn changed, when the daemon was able to snapshot them. */
  changes: FsTurnChanges | null;
  /**
   * True for a turn that came from an imported conversation.
   *
   * Its messages carry the time they were written there, and none of them is
   * live: an imported thread has no session until the person writes again.
   */
  imported?: boolean;
  /**
   * The daemon turn a user-message cue really belongs to.
   *
   * A live user message is shown as its own row with a `cue:` id, while the
   * agent's work is a second row with the real turn id. Imported history has
   * no such second row, so the cue keeps the real id for a fork to name.
   *
   * A cue with no `forkTurnId` is a prompt this projection could not tie to a
   * turn — an older journal's queued prompt filed under the turn it waited
   * behind — and no fork is offered from it.
   */
  forkTurnId?: TurnId;
  /**
   * Harness that ran this turn, when the daemon reported one.
   *
   * A thread can switch harness between turns, so a turn keeps its own
   * provider instead of borrowing the summary's current one.
   */
  harness?: HarnessKind;
  /**
   * True for a synthetic row that only carries a quiet divider.
   *
   * It has no agent header, live line or turn actions: a harness switch landed
   * between turns, so it belongs between their rows, not inside either.
   */
  divider?: boolean;
};

export type PendingMessage = {
  /** Accepted by the daemon, awaiting the page containing this durable row. */
  queuedId?: string;
  id: string;
  text: string;
  attachments: Attachment[];
  at: string;
  sending: boolean;
  /** Held by the outbox until the connection is back (ADR-093). */
  waiting?: boolean;
  /**
   * Never confirmed: the host refused it after the composer cleared, or stayed
   * out of reach. The row keeps the text and offers Retry (ADR-093).
   */
  unsent?: boolean;
  /**
   * With `unsent`: it may already be in the thread, and the daemon cannot
   * recognise a repeat, so only an explicit Send again sends it (ADR-093).
   */
  uncertain?: boolean;
  /** With `unsent`: what the computer said when it refused it, for this session. */
  why?: string | undefined;
  /**
   * Sent to a daemon that names its own item ids: equal text is the only way
   * to match its transcript row. Every other row matches by its id alone.
   */
  legacy?: boolean;
};

export type ApprovalState = {
  /**
   * `unclear`: the answer was written but no reply came back (the connection
   * dropped). The card stays answerable; the daemon's `approval_resolved`
   * settles it if the answer arrived (ADR-210).
   */
  status: "pending" | "sending" | "resolved" | "error" | "unclear";
  decision?: ApprovalDecision;
  /**
   * It ended with no answer and nobody named as answering: its turn or
   * session did (ADR-196).
   */
  withdrawn?: boolean;
};

export type ThreadLog = {
  turns: StreamTurn[];
  nextSeq: number;
  loaded: boolean;
  loading: boolean;
  approvals: Record<string, ApprovalState>;
  pending: PendingMessage[];
  /** Guest messages waiting for this owner, oldest first. */
  guestRequests: GuestRequest[];
  /**
   * Turns an edit removed from this log.
   *
   * A rewind cuts at one cue and drops every turn from there on. An event for
   * one of those turns that arrives afterwards — a steer whose write was still
   * in flight — must not reopen a turn the person already removed.
   */
  cutTurns: TurnId[];
  /**
   * Shown from this device's saved threads (ADR-094), not yet caught up.
   *
   * Live events are not folded into it: it may stop short of the cursor
   * they continue from. Opening the thread while connected reads the gap
   * after `nextSeq` (or the whole log when `truncated`) and clears this.
   */
  cached?: boolean;
  /** The saved copy kept only the newest turns, so it reloads whole. */
  truncated?: boolean;
  /**
   * Read from this device's storage, not from this connection. It is extended
   * from `nextSeq` only when the daemon confirmed a cursor at or past it on
   * the same journal; otherwise it is reloaded whole (ADR-094).
   */
  saved?: boolean;
  /**
   * Live events that arrived while the log was loading, in arrival order.
   * The load merges them by sequence onto what it read, so an event the
   * pages did not include is never lost and one they did is never doubled.
   */
  held?: Array<{ seq: number; event: Event }>;
  /** More live events arrived during the load than are held; it reads the gap again. */
  heldOverflow?: boolean;
  /**
   * Older events exist below this sequence (ADR-229): the log was read from
   * its newest turns, and the stream offers the turns before on scroll.
   */
  earlier?: number;
  /** The turns before `earlier` are being read. */
  loadingEarlier?: boolean;
  /** The last read of the turns before `earlier` failed; the stream offers a retry. */
  earlierFailed?: boolean;
  /**
   * Updates this partial log (one with `earlier`) could not place because
   * the row they change lies in turns not read yet, by the row they change
   * (ADR-229). Each update replaces its row whole, so only the newest is
   * kept. They are applied when the older turns join the log.
   */
  unplaced?: Record<string, { seq: number; event: Event }>;
  /**
   * This partial log met a rewind it cannot apply (its message lies in turns
   * not read yet), or one that left it with no turns while older ones exist:
   * what it shows is wrong, so it is read again from its newest turns.
   */
  needsTail?: boolean;
};

export function createThreadLog(): ThreadLog {
  return {
    turns: [],
    nextSeq: 0,
    loaded: false,
    loading: false,
    approvals: {},
    pending: [],
    guestRequests: [],
    cutTurns: [],
  };
}

/**
 * Whether a turn is one an agent really ran.
 *
 * A harness-switch divider and a user-message cue are synthetic rows: neither
 * has an agent turn behind it, so neither can own a turn scope, a change set or
 * a receipt.
 */
export function isRealTurn(turn: StreamTurn): boolean {
  return !turn.divider && !turn.id.startsWith("cue:user:");
}

/** The newest turn an agent really ran, or `null` before one did. */
export function latestRealTurn(turns: readonly StreamTurn[] | undefined): StreamTurn | null {
  if (!turns) return null;
  for (let index = turns.length - 1; index >= 0; index -= 1) {
    const turn = turns[index];
    if (turn && isRealTurn(turn)) return turn;
  }
  return null;
}

/**
 * A log being folded, copied on first write (ADR-114).
 *
 * The fold never changes what it was given. The log object and its `turns`
 * array are copied once, the first time an event changes anything; a turn is
 * copied once, the first time an event touches it; item objects are replaced,
 * never edited. Everything an event did not touch keeps its identity, so a
 * row whose turn did not change can skip rendering, and a replay folds a
 * batch of pages into one draft instead of copying every turn per event.
 */
type Draft = {
  log: ThreadLog;
  /** `log` is this draft's own copy, with its own `turns` array. */
  writable: boolean;
  /** Turns this draft copied or created, which it may change in place. */
  owned: Set<StreamTurn>;
  /** The sequence of the event being folded, when known. */
  seq?: number;
  /**
   * Where the tool calls of this draft's own turns sit, for a batch only: one
   * event is not worth an index. It ends with the draft.
   */
  toolPlaces?: Map<StreamTurn, ToolPlaces>;
};

/** Tool rows among a turn's first `scanned` items, by item id. */
type ToolPlaces = { at: Map<string, number>; scanned: number };

function startDraft(source: ThreadLog): Draft {
  return { log: source, writable: false, owned: new Set() };
}

/** Whether the log was read from its newest turns and still lacks older ones (ADR-229). */
function isPartial(log: ThreadLog): boolean {
  return log.earlier !== undefined;
}

/**
 * Keeps an update a partial log cannot place for when its older turns join
 * (ADR-229). A newer update of the same row replaces an older one: each
 * replaces the row whole, as a full fold would leave it.
 */
function holdUnplaced(draft: Draft, key: string, event: Event): void {
  const log = writable(draft);
  log.unplaced = { ...log.unplaced, [key]: { seq: draft.seq ?? log.nextSeq, event } };
}

function writable(draft: Draft): ThreadLog {
  if (!draft.writable) {
    draft.log = { ...draft.log, turns: [...draft.log.turns] };
    draft.writable = true;
  }
  return draft.log;
}

/** The turn at `index`, copied into the draft if it is not already its own. */
function ownTurnAt(draft: Draft, index: number): StreamTurn {
  const log = writable(draft);
  const turn = log.turns[index] as StreamTurn;
  if (draft.owned.has(turn)) return turn;
  const copy: StreamTurn = { ...turn, items: [...turn.items] };
  log.turns[index] = copy;
  draft.owned.add(copy);
  return copy;
}

function addTurn(draft: Draft, turn: StreamTurn): void {
  writable(draft).turns.push(turn);
  draft.owned.add(turn);
}

/** Newest first: almost every event lands on one of the last rows. */
function turnIndex(log: ThreadLog, turnId: TurnId): number {
  for (let index = log.turns.length - 1; index >= 0; index -= 1) {
    if (log.turns[index]?.id === turnId) return index;
  }
  return -1;
}

function latestRunningTurnIndex(log: ThreadLog): number {
  for (let index = log.turns.length - 1; index >= 0; index -= 1) {
    if (log.turns[index]?.status === "running") return index;
  }
  return -1;
}

/** A row that shows a person's prompt, not the daemon turn behind it. */
function isCue(turn: StreamTurn): boolean {
  return turn.id.startsWith("cue:");
}

/**
 * The newest row that is a daemon turn, skipping the prompt cues.
 *
 * A replayed error or limit names no turn, so it belongs to the turn it
 * followed. When that turn is already settled, the last cue would otherwise
 * take the row and show the person's prompt as an agent-styled block.
 */
function lastDaemonTurnIndex(log: ThreadLog): number {
  for (let index = log.turns.length - 1; index >= 0; index -= 1) {
    const turn = log.turns[index];
    if (turn && !isCue(turn)) return index;
  }
  return -1;
}

function ensureTurn(draft: Draft, turnId: TurnId, startedAt: string): StreamTurn {
  const index = turnIndex(draft.log, turnId);
  if (index >= 0) return ownTurnAt(draft, index);
  const turn: StreamTurn = {
    id: turnId,
    startedAt,
    status: "running",
    items: [],
    usage: null,
    changes: null,
  };
  addTurn(draft, turn);
  return turn;
}

/**
 * Drops the in-flight rows a rebuilt log already holds: a row whose own item
 * id is in the transcript (ADR-093). A row still sending or waiting has no
 * journaled item, so it always stays. A row for a daemon that names its own
 * ids (`legacy`) stays too: a rebuild folds every message at the time of the
 * fold, so equal words cannot tell this send from an earlier one, and its
 * item clears it when it arrives.
 */
export function withoutDeliveredPending(log: ThreadLog): ThreadLog {
  if (log.pending.length === 0) return log;
  const pending = log.pending.filter(
    (message) => message.sending || message.legacy === true || !messageExists(log, message.id),
  );
  return pending.length === log.pending.length ? log : { ...log, pending };
}

/** Whether the transcript holds the message `itemId`. */
export function messageExists(log: ThreadLog, itemId: string): boolean {
  return log.turns.some((turn) =>
    turn.items.some((item) => item.kind === "message" && item.itemId === itemId),
  );
}

/** Whether a copied (imported) cue names this daemon turn. */
function hasImportedCue(log: ThreadLog, turnId: TurnId): boolean {
  return log.turns.some((candidate) => candidate.forkTurnId === turnId && candidate.imported);
}

/**
 * Where a tool call sits in `turn`, one of the draft's own turns, or -1.
 *
 * A batch reads each item once however many calls it folds. That holds
 * because a fold only appends items to a turn or replaces one in place with a
 * row of the same kind, and a tool row keeps its id: a place never changes,
 * and items appended since the last look are read on the next. A single event
 * looks from the end, where a running call almost always is.
 */
function toolIndex(draft: Draft, turn: StreamTurn, itemId: string): number {
  if (!draft.toolPlaces) {
    for (let index = turn.items.length - 1; index >= 0; index -= 1) {
      const item = turn.items[index];
      if (item?.kind === "tool" && item.itemId === itemId) return index;
    }
    return -1;
  }
  let places = draft.toolPlaces.get(turn);
  if (!places) {
    places = { at: new Map(), scanned: 0 };
    draft.toolPlaces.set(turn, places);
  }
  for (; places.scanned < turn.items.length; places.scanned += 1) {
    const item = turn.items[places.scanned];
    if (item?.kind === "tool") places.at.set(item.itemId, places.scanned);
  }
  return places.at.get(itemId) ?? -1;
}

function upsertTool(draft: Draft, turn: StreamTurn, toolCall: ToolCall): void {
  const id = `tool:${toolCall.tool_call_id}`;
  const index = toolIndex(draft, turn, id);
  const previous = index >= 0 ? turn.items[index] : undefined;
  // A later update (ACP sends diff content on the first frame only) must not
  // wipe what an earlier one counted.
  const stats = toolCall.stats ?? (previous?.kind === "tool" ? previous.toolCall.stats : undefined);
  const item: ToolItem = {
    kind: "tool",
    itemId: id,
    toolCall: stats === undefined ? toolCall : { ...toolCall, stats },
  };
  if (index >= 0) {
    turn.items[index] = item;
  } else {
    turn.items.push(item);
  }
}

function upsertDelegated(turn: StreamTurn, item: DelegatedItem): void {
  const index = turn.items.findIndex(
    (candidate) => candidate.kind === "delegated" && candidate.subagentId === item.subagentId,
  );
  if (index >= 0) {
    turn.items[index] = item;
  } else {
    turn.items.push(item);
  }
}

/**
 * Where a message sits in its turn. Read from the end: a streamed delta
 * almost always lands on the newest item, so a long turn is not scanned from
 * its first item on every delta (T3 Code "a streaming reply finds its row
 * without scanning the thread"). Each id is upserted, so it appears once.
 */
function messageIndex(turn: StreamTurn, itemId: string): number {
  for (let index = turn.items.length - 1; index >= 0; index -= 1) {
    const item = turn.items[index];
    if (item?.kind === "message" && item.itemId === itemId) return index;
  }
  return -1;
}

/**
 * Fold one protocol event into a thread log.
 *
 * Every thread-scoped event names its thread and turn, so no ownership is
 * inferred from "the last event we saw". The result shares every turn the
 * event did not touch with `source`, and is `source` itself when the event
 * changed nothing.
 */
export function foldEvent(
  source: ThreadLog,
  event: Event,
  options: { at?: string; seq?: number } = {},
): ThreadLog {
  const draft = startDraft(source);
  if (options.seq !== undefined) draft.seq = options.seq;
  foldInto(draft, event, options.at ?? new Date().toISOString());
  return draft.log;
}

/**
 * Folds events in sequence order onto a log, skipping any at or below its
 * cursor and moving the cursor to the last one folded.
 *
 * One draft serves the whole batch, so each turn is copied at most once
 * however many events touch it: a replay of N events costs O(N), not
 * O(N × turns) (ADR-114).
 */
export function foldEvents(
  source: ThreadLog,
  entries: Iterable<{ seq: number; event: Event }>,
): ThreadLog {
  const draft = startDraft(source);
  draft.toolPlaces = new Map();
  for (const { seq, event } of entries) {
    if (seq <= draft.log.nextSeq) continue;
    draft.seq = seq;
    foldInto(draft, event, new Date().toISOString());
    writable(draft).nextSeq = seq;
  }
  return draft.log;
}

/**
 * Puts the turns read before a log's `earlier` cut in front of it (ADR-229).
 *
 * `older` is the fold of the events below the cut alone, itself folded as a
 * partial log. The daemon cuts where no turn was running, keeps every rewind
 * with the message it removed and every notice with its turn, so the two
 * folds join as one fold of the whole range would. A turn found on both
 * sides (a settled turn's late row after the cut) keeps its place and the
 * items of both. The updates either side could not place (a task's or a
 * secret card's row in an older turn) are applied to the joined log in
 * order; any still unplaced wait for the next join. Guest messages and
 * in-flight sends are the log's own: a tail read already carried every
 * guest message still waiting. `earlier` is the cut below the older turns,
 * if any is left.
 */
export function prependEarlier(
  older: ThreadLog,
  log: ThreadLog,
  earlier: number | undefined,
): ThreadLog {
  const later = new Map(log.turns.map((turn, index) => [turn.id, index]));
  const joined = new Set<string>();
  const turns: StreamTurn[] = [];
  for (const turn of older.turns) {
    if (log.cutTurns.includes(turn.id)) continue;
    const index = later.get(turn.id);
    if (index === undefined) {
      turns.push(turn);
    } else {
      turns.push(joinTurn(turn, log.turns[index] as StreamTurn));
      joined.add(turn.id);
    }
  }
  // A provider switch after the cut names the harness every turn before it
  // ran on, as its fold would have marked them.
  const firstSwitch = log.turns
    .flatMap((turn) => (turn.divider ? turn.items : []))
    .find((item): item is HarnessSwitchItem => item.kind === "harness_switch");
  if (firstSwitch) {
    for (let index = 0; index < turns.length; index += 1) {
      const turn = turns[index] as StreamTurn;
      if (!turn.divider && !turn.harness) turns[index] = { ...turn, harness: firstSwitch.from };
    }
  }
  for (const turn of log.turns) if (!joined.has(turn.id)) turns.push(turn);
  const {
    earlier: _earlier,
    loadingEarlier: _loading,
    earlierFailed: _failed,
    unplaced: _unplaced,
    ...rest
  } = log;
  const result: ThreadLog = {
    ...rest,
    turns,
    approvals: { ...older.approvals, ...log.approvals },
    cutTurns: [...older.cutTurns.filter((id) => !log.cutTurns.includes(id)), ...log.cutTurns],
    ...(earlier === undefined ? {} : { earlier }),
  };
  // The log's own updates are newer than the older side's, so they win a
  // row both name.
  const waiting = Object.values({ ...older.unplaced, ...log.unplaced }).sort(
    (left, right) => left.seq - right.seq,
  );
  if (waiting.length === 0) return result;
  const draft = startDraft(result);
  const at = new Date().toISOString();
  for (const { seq, event } of waiting) {
    draft.seq = seq;
    foldInto(draft, event, at);
  }
  return draft.log;
}

/** One turn read on both sides of a cut: its older copy, then what came after. */
function joinTurn(older: StreamTurn, later: StreamTurn): StreamTurn {
  const items = [...older.items];
  // The first place of each id, whatever its kind.
  const places = new Map<string, number>();
  items.forEach((item, index) => {
    if (!places.has(item.itemId)) places.set(item.itemId, index);
  });
  for (const item of later.items) {
    const index = places.get(item.itemId);
    if (index !== undefined) {
      items[index] = item;
    } else {
      places.set(item.itemId, items.length);
      items.push(item);
    }
  }
  return {
    ...later,
    ...older,
    items,
    // A settled turn never runs again; a late row only looked like it did.
    status: older.status === "running" ? later.status : older.status,
    usage: later.usage ?? older.usage,
    changes: later.changes ?? older.changes,
  };
}

function foldInto(draft: Draft, event: Event, at: string): void {
  if (event.type === "thread_upserted") return;

  // A turn an edit removed is gone for good, and a new turn never reuses an id.
  // A late event from one of them (a steer written after its turn settled) must
  // not fold it back into the transcript behind the cut.
  if (
    "turn_id" in event &&
    event.turn_id !== undefined &&
    draft.log.cutTurns.includes(event.turn_id)
  ) {
    return;
  }

  switch (event.type) {
    case "turn_started": {
      const index = turnIndex(draft.log, event.turn_id);
      let existing: StreamTurn;
      if (index >= 0) {
        existing = ownTurnAt(draft, index);
      } else {
        existing = {
          id: event.turn_id,
          startedAt: event.started_at,
          status: "running",
          items: [],
          usage: null,
          changes: null,
          ...(event.harness ? { harness: event.harness } : {}),
        };
        addTurn(draft, existing);
      }
      existing.status = "running";
      if (!existing.startedAt) existing.startedAt = event.started_at;
      if (event.harness) existing.harness = event.harness;
      // A copied turn's cue already says it came from a finished conversation.
      // Mark the daemon row too, so a prompt-only copy (whose own row stays
      // empty) never shows a "Finished" receipt it did not earn.
      if (hasImportedCue(draft.log, event.turn_id)) existing.imported = true;
      return;
    }

    case "harness_switched": {
      // Every turn journaled before a switch ran on the harness it names, even
      // when its own `TurnStarted` predates the field. Backfilling from the
      // divider is what keeps an older turn labelled with the provider that
      // really ran it instead of the thread's current one.
      for (let index = 0; index < draft.log.turns.length; index += 1) {
        const turn = draft.log.turns[index] as StreamTurn;
        if (!turn.divider && !turn.harness) ownTurnAt(draft, index).harness = event.from;
      }
      const id = `switch:${event.from}:${event.to}:${at}`;
      // A switch always happens between turns. A new row keeps it in
      // chronological place and keeps both neighbouring turns intact; the
      // same event folded twice is not shown twice.
      if (turnIndex(draft.log, id) >= 0) return;
      const item: HarnessSwitchItem = {
        kind: "harness_switch",
        itemId: id,
        from: event.from,
        to: event.to,
      };
      addTurn(draft, {
        id,
        startedAt: at,
        status: "completed",
        items: [item],
        usage: null,
        changes: null,
        divider: true,
      });
      return;
    }

    case "thread_moved": {
      // A move happens between turns, like a provider switch: its own row.
      const id = `moved:${event.to}:${at}`;
      if (turnIndex(draft.log, id) >= 0) return;
      const item: ThreadMovedItem = {
        kind: "thread_moved",
        itemId: id,
        from: event.from,
        to: event.to,
      };
      addTurn(draft, {
        id,
        startedAt: at,
        status: "completed",
        items: [item],
        usage: null,
        changes: null,
        divider: true,
      });
      return;
    }

    case "message_delta": {
      const turn = ensureTurn(draft, event.turn_id, at);
      const index = messageIndex(turn, event.item_id);
      const existing = index >= 0 ? (turn.items[index] as MessageItem) : null;
      if (existing) {
        turn.items[index] = { ...existing, text: existing.text + event.text, streaming: true };
      } else {
        turn.items.push({
          kind: "message",
          itemId: event.item_id,
          role: "assistant",
          text: event.text,
          attachments: [],
          streaming: true,
        });
      }
      turn.status = "running";
      return;
    }

    case "item_completed": {
      const { item, turn_id } = event;
      // An imported message carries when it was written in its own
      // conversation; a live one has no source time and keeps the journal's.
      const itemAt = event.at ?? at;
      // Imported history was already finished when it was written, and no
      // turn completion will follow it, so its turn settles here.
      const imported = event.at != null;
      if (item.kind === "message") {
        if (item.role === "user") {
          if (messageExists(draft.log, item.item_id)) {
            // A repeat of an item already folded (a rebuild's page and its
            // held copy) still clears the in-flight row with its id, or that
            // row would stay below the transcript as a second copy for good.
            const own = draft.log.pending.findIndex((message) => message.id === item.item_id);
            if (own >= 0) {
              writable(draft).pending = draft.log.pending.filter((_, index) => index !== own);
            }
            return;
          }
          // A row sent with a client message id carries the item id the
          // daemon journals it under (ADR-093). A keyed item replaces only the
          // row with its id: never a different reply with the same words, or
          // one still waiting. Equal text matches only an item a daemon named
          // itself, and only a row actually sent to such a daemon.
          const pending = draft.log.pending;
          const pendingIndex = item.item_id.startsWith("item_client_")
            ? pending.findIndex((message) => message.id === item.item_id)
            : pending.findIndex(
                (message) => message.legacy === true && message.text.trim() === item.text.trim(),
              );
          if (pendingIndex >= 0) {
            writable(draft).pending = pending.filter((_, index) => index !== pendingIndex);
          }
          const cue: StreamTurn = {
            id: `cue:user:${item.item_id}`,
            startedAt: itemAt,
            status: "completed",
            items: [
              {
                kind: "message",
                itemId: item.item_id,
                role: "user",
                text: item.text,
                attachments: item.attachments,
                streaming: false,
              },
            ],
            usage: null,
            changes: null,
          };
          // The cue names the daemon turn it belongs to. A fork from this row
          // is only offered once that turn has settled, which the live daemon
          // row says; copied history has no live row and is settled by
          // definition.
          //
          // An older journal filed a queued prompt under the turn it waited
          // behind. That prompt is not the turn's own, and the event does not
          // name the turn it really became, so this row has no owner to fork
          // from: leaving `forkTurnId` unset is what refuses it. The same rule
          // as the daemon's replay, where such a prompt is never attached to a
          // later turn that already has one.
          const ownerIndex = turnIndex(draft.log, turn_id);
          const owner = ownerIndex >= 0 ? draft.log.turns[ownerIndex] : undefined;
          const queuedBehindAnOpenTurn =
            owner !== undefined &&
            owner.status === "running" &&
            draft.log.turns.some(
              (candidate) => candidate.id.startsWith("cue:") && candidate.forkTurnId === turn_id,
            );
          if (!queuedBehindAnOpenTurn) cue.forkTurnId = turn_id;
          if (imported) cue.imported = true;
          addTurn(draft, cue);
          return;
        }

        const turn = ensureTurn(draft, turn_id, itemAt);
        if (imported) {
          turn.imported = true;
          turn.status = "completed";
        }
        const index = messageIndex(turn, item.item_id);
        const existing = index >= 0 ? (turn.items[index] as MessageItem) : null;
        if (existing) {
          turn.items[index] = { ...existing, text: item.text, streaming: false };
        } else {
          turn.items.push({
            kind: "message",
            itemId: item.item_id,
            role: item.role,
            text: item.text,
            attachments: item.attachments,
            streaming: false,
          });
        }
        return;
      }

      const turn = ensureTurn(draft, turn_id, itemAt);
      if (imported) {
        turn.imported = true;
        turn.status = "completed";
      }
      if (item.kind === "tool_call") {
        upsertTool(draft, turn, item.tool_call);
      } else {
        upsertDelegated(turn, {
          kind: "delegated",
          itemId: item.item_id,
          subagentId: item.subagent_id,
          threadId: item.thread_id,
          task: item.task,
          harness: item.harness,
          host: item.host,
          model: item.model,
          state: item.state,
          agentState: item.agent_state,
        });
      }
      return;
    }

    case "subagent_spawned":
    case "subagent_updated":
    case "subagent_finished": {
      const subagent = event.subagent;
      for (let turnAt = 0; turnAt < draft.log.turns.length; turnAt += 1) {
        const found = (draft.log.turns[turnAt] as StreamTurn).items.findIndex(
          (item) => item.kind === "delegated" && item.subagentId === subagent.subagent_id,
        );
        if (found < 0) continue;
        const turn = ownTurnAt(draft, turnAt);
        const current = turn.items[found];
        if (current?.kind !== "delegated") continue;
        turn.items[found] = {
          ...current,
          threadId: subagent.child_thread_id,
          task: subagent.task,
          harness: subagent.harness,
          host: subagent.host,
          model: subagent.model,
          state: subagent.state,
          agentState: subagent.agent_state,
        };
      }
      return;
    }

    case "compaction_recorded":
    case "compaction_updated": {
      const record = event.record;
      const itemId = `compaction:${record.id}`;
      const item: CompactionItem = { kind: "compaction", itemId, record };
      // An update replaces the row wherever it already is.
      for (let index = draft.log.turns.length - 1; index >= 0; index -= 1) {
        const found = (draft.log.turns[index] as StreamTurn).items.findIndex(
          (candidate) => candidate.kind === "compaction" && candidate.itemId === itemId,
        );
        if (found >= 0) {
          ownTurnAt(draft, index).items[found] = item;
          return;
        }
      }
      // A journal written before the daemon left the field out holds `null`
      // for a compaction between turns: both mean "no turn".
      const turnId: string | null | undefined = event.turn_id;
      if (turnId !== undefined && turnId !== null) {
        const index = turnIndex(draft.log, turnId);
        if (index >= 0) {
          ownTurnAt(draft, index).items.push(item);
          return;
        }
        // Its turn may not be read yet (ADR-229).
        if (isPartial(draft.log)) {
          holdUnplaced(draft, itemId, event);
          return;
        }
        ensureTurn(draft, turnId, record.started_at).items.push(item);
        return;
      }
      // A compaction between turns (Compact now done by rein) is its own
      // quiet row, like a harness switch.
      if (turnIndex(draft.log, itemId) >= 0) return;
      addTurn(draft, {
        id: itemId,
        startedAt: record.started_at,
        status: "completed",
        items: [item],
        usage: null,
        changes: null,
        divider: true,
      });
      return;
    }

    case "native_subagent_updated": {
      const subagent = event.subagent;
      const itemId = `native:${subagent.task_id}`;
      // An update stays with the row the subagent already has, wherever it
      // landed; a first view goes to the turn it started in.
      let turnAt = -1;
      for (let index = draft.log.turns.length - 1; index >= 0; index -= 1) {
        if (
          (draft.log.turns[index] as StreamTurn).items.some(
            (item) => item.kind === "native_subagent" && item.itemId === itemId,
          )
        ) {
          turnAt = index;
          break;
        }
      }
      if (turnAt < 0) turnAt = turnIndex(draft.log, event.turn_id);
      // Its row may be in a turn not read yet (a task that started many
      // turns ago and only now finished): it waits for that turn (ADR-229).
      if (turnAt < 0 && isPartial(draft.log)) {
        holdUnplaced(draft, itemId, event);
        return;
      }
      // A late update for a turn this log no longer has (a restart re-keyed
      // it) joins the newest agent turn instead of opening a running one.
      if (turnAt < 0) turnAt = lastDaemonTurnIndex(draft.log);
      if (turnAt < 0) return;
      const turn = ownTurnAt(draft, turnAt);
      const item: NativeSubagentItem = { kind: "native_subagent", itemId, subagent };
      const found = turn.items.findIndex(
        (candidate) => candidate.kind === "native_subagent" && candidate.itemId === itemId,
      );
      if (found >= 0) {
        turn.items[found] = item;
      } else {
        turn.items.push(item);
      }
      return;
    }

    case "tool_call": {
      const turn = ensureTurn(draft, event.turn_id, event.tool_call.started_at);
      // An ended turn runs nothing (ADR-196): a late "running" update for one
      // of its calls never puts a spinner back. The daemon already drops every
      // late update for a call its settlement closed, results included; a
      // finished result landing here can only come from an older daemon.
      if (turn.status !== "running" && event.tool_call.status === "running") {
        if (toolIndex(draft, turn, `tool:${event.tool_call.tool_call_id}`) >= 0) return;
        upsertTool(draft, turn, { ...event.tool_call, status: "failed", completed_at: at });
        return;
      }
      upsertTool(draft, turn, event.tool_call);
      return;
    }

    case "plan": {
      // ACP sends the whole plan on every update, so the newest list replaces
      // the previous one instead of appending another block per step.
      const turn = ensureTurn(draft, event.turn_id, at);
      const item: PlanItem = {
        kind: "plan",
        itemId: `plan:${event.turn_id}`,
        entries: event.entries,
      };
      const index = turn.items.findIndex((candidate) => candidate.kind === "plan");
      if (index >= 0) {
        turn.items[index] = item;
      } else {
        turn.items.push(item);
      }
      turn.status = "running";
      return;
    }

    case "approval_requested": {
      const turn = ensureTurn(draft, event.turn_id, at);
      const id = `approval:${event.approval_id}`;
      if (!turn.items.some((item) => item.kind === "approval" && item.itemId === id)) {
        turn.items.push({
          kind: "approval",
          itemId: id,
          approvalId: event.approval_id,
          approvalKind: event.kind,
          prompt: event.prompt,
          options: event.options,
          questions: event.questions ?? [],
          subagentId: event.subagent_id ?? null,
          nativeSubagent: event.native_subagent ?? null,
        });
      }
      if (!draft.log.approvals[event.approval_id]) {
        const log = writable(draft);
        log.approvals = { ...log.approvals, [event.approval_id]: { status: "pending" } };
      }
      return;
    }

    case "approval_resolved": {
      const log = writable(draft);
      // An answer that is not told is one all the same.
      const isAnswered =
        event.option_id != null || event.by_device != null || event.public_answer === false;
      log.approvals = {
        ...log.approvals,
        [event.approval_id]: {
          ...log.approvals[event.approval_id],
          status: "resolved",
          ...(isAnswered ? {} : { withdrawn: true }),
        },
      };
      if (isAnswered) keepAnswers(draft, event);
      return;
    }

    case "guest_requested": {
      // A guest message is not part of the transcript until the owner sends
      // it, so it waits in its own list and renders as a card above the
      // composer.
      const request = event.request;
      if (!draft.log.guestRequests.some((entry) => entry.request_id === request.request_id)) {
        const log = writable(draft);
        log.guestRequests = [...log.guestRequests, request];
      }
      return;
    }

    case "guest_request_resolved": {
      const log = writable(draft);
      log.guestRequests = log.guestRequests.filter(
        (entry) => entry.request_id !== event.request_id,
      );
      return;
    }

    case "thread_rewound": {
      // The edited message's cue and every later turn leave the active thread.
      // The prompt itself comes back only to the device that asked, in the
      // request's answer, so a replay never reopens a composer.
      const index = draft.log.turns.findIndex((turn) =>
        turn.items.some((item) => item.kind === "message" && item.itemId === event.before_item_id),
      );
      if (index >= 0) {
        const log = writable(draft);
        log.cutTurns = [...log.cutTurns, ...log.turns.slice(index).map((turn) => turn.id)];
        log.turns = log.turns.slice(0, index);
        // Everything read was removed, but older turns stand: read the
        // newest of them rather than show an empty thread (ADR-229).
        if (isPartial(log) && log.turns.length === 0) log.needsTail = true;
      } else if (isPartial(draft.log)) {
        // The edited message lies in turns not read yet: every turn read
        // after it is gone, and an older page would bring removed turns
        // back. What this log shows is wrong; it is read again (ADR-229).
        writable(draft).needsTail = true;
      }
      return;
    }

    case "turn_completed": {
      const turn = ensureTurn(draft, event.turn_id, at);
      turn.status = event.status;
      turn.usage = event.usage;
      if (event.changes) turn.changes = event.changes;
      // The daemon row of a copied prompt-only turn is created here (there are
      // no items to create it earlier); its cue says it is copied history.
      if (hasImportedCue(draft.log, event.turn_id)) turn.imported = true;
      for (let index = 0; index < turn.items.length; index += 1) {
        const item = turn.items[index];
        if (item?.kind === "message" && item.streaming) {
          turn.items[index] = { ...item, streaming: false };
        }
        // A tool call cannot outlive its turn either (ADR-196): the daemon
        // closes it in the same append, and an older daemon that did not
        // leaves it here to be shown stopped instead of running for good.
        if (item?.kind === "tool" && item.toolCall.status === "running") {
          turn.items[index] = {
            ...item,
            toolCall: {
              ...item.toolCall,
              status: "failed",
              completed_at: item.toolCall.completed_at ?? at,
            },
          };
        }
        // A card cannot outlive the turn that asked (ADR-151). A subagent's
        // card shown here was asked in the child's turn, not this one: it
        // ends with its own resolution.
        if (
          item?.kind === "secret_request" &&
          item.status === "pending" &&
          !item.request.asked_in
        ) {
          turn.items[index] = { ...item, status: "cancelled" };
        }
      }
      return;
    }

    case "secret_requested": {
      const turn = ensureTurn(draft, event.turn_id, at);
      const itemId = `secret:${event.request.request_id}`;
      if (!turn.items.some((item) => item.itemId === itemId)) {
        turn.items.push({
          kind: "secret_request",
          itemId,
          request: event.request,
          status: "pending",
        });
      }
      return;
    }

    case "secret_request_resolved": {
      const itemId = `secret:${event.request_id}`;
      for (let index = draft.log.turns.length - 1; index >= 0; index -= 1) {
        const at = (draft.log.turns[index] as StreamTurn).items.findIndex(
          (item) => item.itemId === itemId,
        );
        if (at < 0) continue;
        const turn = ownTurnAt(draft, index);
        const item = turn.items[at] as SecretRequestItem;
        turn.items[at] = { ...item, status: event.status };
        return;
      }
      // Its card may be in a turn not read yet: it waits for it (ADR-229).
      if (isPartial(draft.log)) holdUnplaced(draft, itemId, event);
      return;
    }

    case "usage_limit_hit": {
      // A replayed transcript settles each turn before its rows arrive, so a
      // copied limit row has no running turn to join; it belongs to the turn
      // it followed, exactly as the live stream attaches it to the newest one.
      // A prompt cue is never that turn.
      const index = pickTurnForNotice(draft.log);
      if (index < 0) return;
      if ((draft.log.turns[index] as StreamTurn).items.some((item) => item.kind === "limit")) {
        return;
      }
      const turn = ownTurnAt(draft, index);
      turn.items.push({
        kind: "limit",
        itemId: `limit:${turn.id}`,
        resetAt: event.reset_at,
        autoResume: event.auto_resume,
      });
      return;
    }

    case "system_notice":
    case "error": {
      // Same as a limit row: a copied diagnostic belongs to the turn it followed,
      // which the replay has already settled. A prompt cue is never that turn.
      const index = pickTurnForNotice(draft.log);
      if (index < 0) return;
      const turn = ownTurnAt(draft, index);
      if (event.type === "system_notice") {
        turn.items.push({
          kind: "system_notice",
          itemId: `notice:${turn.id}:${turn.items.length}`,
          message: event.message,
        });
        return;
      }
      turn.items.push({
        kind: "error",
        itemId: `error:${turn.id}:${turn.items.length}`,
        message: event.message,
        hint: event.hint,
        retryable: event.retryable,
      });
      return;
    }

    default:
      return;
  }
}

/** An answered question keeps its answers in its place in the turn (ADR-315). */
function keepAnswers(draft: Draft, event: Extract<Event, { type: "approval_resolved" }>): void {
  const itemId = `approval:${event.approval_id}`;
  for (let index = draft.log.turns.length - 1; index >= 0; index -= 1) {
    const at = (draft.log.turns[index] as StreamTurn).items.findIndex(
      (item) => item.kind === "approval" && item.itemId === itemId,
    );
    if (at < 0) continue;
    const item = draft.log.turns[index]?.items[at] as ApprovalItem;
    // Only a question has words worth keeping: the others show what was allowed
    // by what the agent then did.
    if (item.approvalKind !== "question") return;
    // Old Codex cards never had structured questions or a privacy bit. One of the
    // choices that were on the card is no secret.
    const publicAnswer =
      event.public_answer ??
      (!!item.questions?.length ||
        event.option_id == null ||
        item.options.some(({ id }) => id === event.option_id));
    const answers = publicAnswer ? questionAnswers(item, event.option_id) : [];
    ownTurnAt(draft, index).items[at] = { ...item, publicAnswer, answers };
    return;
  }
  // It may have been asked in a turn not read yet (ADR-229).
  if (isPartial(draft.log)) holdUnplaced(draft, itemId, event);
}

/** The running turn, else the newest daemon turn: where a limit or error row goes. */
function pickTurnForNotice(log: ThreadLog): number {
  const running = latestRunningTurnIndex(log);
  return running >= 0 ? running : lastDaemonTurnIndex(log);
}

/** Turn-level usage totals for the composer/status bar. */
export function totalTokens(usage: Usage): number {
  return usage.input_tokens + usage.output_tokens;
}
