/**
 * Watches the live stream and turns a few events into OS notifications.
 *
 * It is intentionally thin: `logic.ts` decides what and when, `channel.ts`
 * knows how to show it, and this module owns the wiring — the queue timer, the
 * focus snapshot, the host presence snapshot and the click that opens a
 * thread. `NotificationRuntime` takes that wiring as a small environment so
 * tests can drive the real store loop without React or a daemon.
 */

import { getRemoteState, type RemoteState, remoteStore } from "@/features/remote/remoteStore";
import { currentConnectClient } from "@/features/remote/session";
import { openThreadOrSideChat, visibleSideChat } from "@/features/sideChats/navigation";
import type { ConnectDevice, Event, MachineSummary, ThreadId, ThreadSummary, TurnId } from "@/gen";
import type { ConnectionStatus, EventEnvelope } from "@/lib/client/types";
import {
  type AppState,
  clientFor,
  connectedMachines,
  getState,
  onAnyMachineEvent,
  refreshHosts,
  store,
} from "@/lib/store/appStore";
import {
  everyThreadScoped,
  type MachineKey,
  scopedThreadId,
  splitThreadId,
  stableThreadId,
} from "@/lib/store/machines";
import { isLegacyHookNotice } from "@/lib/threadErrors";

import {
  type NotificationChannel,
  type NotificationPermissionState,
  notificationChannel,
  notificationId,
} from "./channel";
import {
  alreadyVisible,
  approvalBody,
  baselineOf,
  draftForEnvelope,
  dropResolvedApproval,
  dropThreadApproval,
  dueNotifications,
  enqueue,
  type FocusSnapshot,
  failedOutcomeDraft,
  finishedDraft,
  finishedTransition,
  type HostState,
  hostPresence,
  type LastTurn,
  type NotificationDraft,
  type NotificationKind,
  type NotificationQueue,
  nextDeadline,
  offlineTransitions,
  type PendingNotification,
  type SummaryBaseline,
  stillOffline,
  threadKey,
} from "./logic";
import { NotificationMemory } from "./memory";
import { onManualPlacement } from "./placement";
import { getNotificationSettings, type NotificationSettings } from "./settings";

/** How often connect's machine list is re-read for host presence. */
const HOST_POLL_MS = 30_000;

/**
 * How long to wait before retrying a flush whose permission query threw.
 *
 * The drafts stay in the queue; without a delay the already-due deadline would
 * arm a zero-millisecond timer and the shell would be asked in a hot loop.
 */
const PERMISSION_RETRY_MS = 5_000;

/** The bits of app state the notifier reads. */
export type RuntimeState = Pick<
  AppState,
  "connection" | "threads" | "hosts" | "lastSyncAt" | "localHostId" | "daemonMachineId"
>;

type OutstandingApproval = {
  /** Mirrored subagent requests can outlive the parent's turn. */
  turnId: TurnId | null;
  /** Null after delivery or when the request was silent from the outset. */
  draft: NotificationDraft | null;
};

type NotificationSource = {
  key: MachineKey | null;
  journalId: string | null;
  status: ConnectionStatus;
  lastSyncAt: number | null;
  cached?: boolean;
};

/** The bits of remote state the notifier reads. */
export type RuntimeRemote = {
  user: RemoteState["user"];
  linkedMachines: MachineSummary[];
  /**
   * Whether the relay honoured `?linked=true`; `null` until a successful
   * linked answer arrives.
   */
  linkedSupported: boolean | null;
  /**
   * The machine the active transport dials, from the persisted descriptor.
   *
   * Pairing writes the relay's `machine_devices` id here and a manual pick
   * writes the chosen machine, so this is the peer for relay and direct
   * addresses alike.
   */
  activeMachineId: string | null;
  /**
   * This device as connect registered it.
   *
   * Never a source for the peer's machine: a web or desktop device's row has
   * no machine id, and even a daemon row would name a different thing.
   */
  device: ConnectDevice | null;
};

/** One linked-machine answer from connect. */
export type PresenceClient = {
  /** The machines this device is linked to, and whether the relay filtered. */
  linkedMachines(): Promise<{ supported: boolean; machines: MachineSummary[] }>;
};

/**
 * Everything `NotificationRuntime` touches outside its own decision logic.
 *
 * Production wires the real stores and shells; tests provide a tiny store and
 * a recording channel.
 */
export type NotificationRuntimeDeps = {
  channel: NotificationChannel;
  state: () => RuntimeState;
  sources: () => Iterable<NotificationSource>;
  remote: () => RuntimeRemote;
  onEvent: (listener: (envelope: EventEnvelope) => void) => () => void;
  onStateChange: (listener: () => void) => () => void;
  onRemoteChange: (listener: () => void) => () => void;
  onManualPlacement?: (listener: (threadId: ThreadId) => void) => () => void;
  openThread?: (threadId: ThreadId) => void;
  refreshHosts: () => void;
  connectClient: () => PresenceClient | null;
  settings: () => NotificationSettings;
  focus: () => FocusSnapshot;
  now?: () => number;
};

function enabledFor(kind: NotificationKind, settings: NotificationSettings): boolean {
  if (kind === "approval") return settings.approvals;
  if (kind === "finished") return settings.finishedTurns;
  return settings.hostOffline;
}

/** When the thread was last opened, on its computer's clock; 0 if never. */
function visitOf(summary: ThreadSummary): number {
  return Date.parse(summary.last_visited_at ?? "") || 0;
}

/** The last visit or activity the summary knows of, on the same clock. */
function latestOf(summary: ThreadSummary): number {
  return Math.max(visitOf(summary), Date.parse(summary.last_activity) || 0);
}

export class NotificationRuntime {
  private readonly deps: NotificationRuntimeDeps;
  private readonly now: () => number;
  private queue: NotificationQueue = {};
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** True while a flush is asking permission or showing its drafts. */
  private flushing = false;
  /** True while due host alerts are waiting on their own presence re-check. */
  private hostFetching = false;
  /** `null` until the first presence snapshot establishes a baseline. */
  private hosts: Record<string, HostState> | null = null;
  /** The last polled connect machine list, while signed in. */
  private machines: MachineSummary[] | null = null;
  /** Whether the relay honours `?linked=true`; null until a poll answers. */
  private linkedSupported: boolean | null = null;
  /**
   * The last summary the live stream sent per thread.
   *
   * Kept apart from list snapshots: a list reply can answer Done before the
   * completion and its upsert arrive, and adopting that placement as the
   * baseline would swallow the very transition the completion explains.
   */
  private readonly streamed = new Map<ThreadId, SummaryBaseline>();
  /**
   * The placement a thread was first seen in through a list response.
   *
   * Used only for threads the stream has not named yet, so a fresh page knows
   * a thread was already Done instead of treating its next tick as a finish.
   */
  private readonly listed = new Map<ThreadId, SummaryBaseline>();
  /** The thread map {@link seedListed} last walked; the same map adds nothing. */
  private seededFrom: Record<ThreadId, ThreadSummary> | null = null;
  /** Times {@link seedListed} walked the threads; for tests. */
  seedWalks = 0;
  /** Threads the daemon reported as subagent children. */
  private readonly childThreads = new Set<ThreadId>();
  /**
   * Live failure reports waiting for a summary to name their thread.
   *
   * Keyed by turn id, not just thread: a queued turn can start before the
   * summary arrives, and its `turn_started` must not erase the failed turn's
   * outcome before the thread is known not to be a child.
   */
  private readonly pendingFailures = new Map<ThreadId, { turnId: TurnId; lastTurn: LastTurn }>();
  /** What each thread's most recent turn did, until the next turn starts. */
  private readonly memory = new NotificationMemory();
  private readonly sessions = new Map<
    MachineKey | null,
    {
      journalId: string | null;
      online: boolean;
      resumed: boolean;
      awaitingList: "seed" | "resume" | null;
      lastSyncAt: number | null;
    }
  >();
  /** Coalescing a newer request must not lose an older one. */
  private readonly approvals = new Map<ThreadId, Map<string, OutstandingApproval>>();
  /**
   * The thread alerts on screen, with the last thing the thread's computer had
   * by then; null until a summary says it.
   */
  private readonly onScreen = new Map<string, { threadId: ThreadId; since: number | null }>();
  /** The thread map {@link dismissRead} last looked at. */
  private readFrom: Record<ThreadId, ThreadSummary> | null = null;
  private started = false;

  constructor(deps: NotificationRuntimeDeps) {
    this.deps = deps;
    this.now = deps.now ?? (() => Date.now());
  }

  /** Starts the watcher; safe to call more than once. */
  start(): void {
    if (this.started) return;
    this.started = true;

    this.seedListed();
    this.updateSessions(true);

    this.deps.channel.onClick((threadId) => {
      if (threadId) this.deps.openThread?.(threadId);
    });
    this.deps.onEvent((envelope) => this.handleEnvelope(envelope));
    this.deps.onStateChange(() => this.onStoreChange());
    this.deps.onRemoteChange(() => this.evaluateHosts());
    this.deps.onManualPlacement?.((threadId) => this.memory.announceFinished(threadId));
    this.evaluateHosts();
  }

  /** Re-reads connect's machine list and the daemon's host list. */
  async pollHosts(): Promise<void> {
    if (!this.deps.settings().hostOffline) {
      this.machines = null;
      this.hosts = null;
      return;
    }
    const remote = this.deps.remote();
    if (remote.user === null) {
      // A direct session has no relay list; the daemon's hosts are enough for
      // the rest of the UI, but the notifier has no presence signal to watch.
      this.machines = null;
      this.deps.refreshHosts();
      this.evaluateHosts();
      return;
    }
    if (this.deps.state().connection.status !== "online") {
      this.machines = null;
      this.hosts = null;
      return;
    }
    this.deps.refreshHosts();
    const client = this.deps.connectClient();
    if (!client) return;
    let answer: { supported: boolean; machines: MachineSummary[] };
    try {
      answer = await client.linkedMachines();
    } catch {
      // A relay that cannot answer says nothing about a host's presence.
      return;
    }
    if (this.deps.state().connection.status !== "online") {
      this.machines = null;
      this.hosts = null;
      return;
    }
    this.linkedSupported = answer.supported;
    this.machines = answer.supported ? answer.machines : null;
    this.evaluateHosts();
  }

  private schedule(notBefore: number | null = null): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    // Host alerts waiting on their own presence request are left out: that
    // request re-checks them when it answers, and scheduling them now would
    // arm a zero-millisecond timer that cannot deliver anything.
    const deadline = nextDeadline(
      this.queue,
      (pending) => this.hostFetching && pending.kind === "host_offline",
    );
    if (deadline === null) return;
    const at = notBefore === null ? deadline : Math.max(deadline, notBefore);
    this.timer = setTimeout(
      () => {
        this.timer = null;
        void this.flush();
      },
      Math.max(0, at - this.now()),
    );
  }

  /**
   * Shows everything due, then re-arms the timer for what is left.
   *
   * Permission is asked before anything leaves the queue, so a shell that
   * cannot answer keeps its drafts for the next attempt. Approved thread
   * drafts are shown right away; a due host alert re-checks presence on its
   * own (`flushHosts`), because a relay request must not hold an approval or a
   * finished turn back.
   */
  private async flush(): Promise<void> {
    if (this.flushing) return;
    this.flushing = true;
    let retryAt: number | null = null;
    try {
      const { ready } = dueNotifications(this.queue, this.now());
      if (ready.length === 0) return;

      let permission: NotificationPermissionState;
      try {
        permission = await this.deps.channel.permission();
      } catch {
        // The queue was not touched: the same drafts are retried, not lost.
        retryAt = this.now() + PERMISSION_RETRY_MS;
        return;
      }
      if (permission !== "granted" && permission !== "unknown") {
        for (const draft of ready) this.takeQueued(draft);
        return;
      }

      const settings = this.deps.settings();
      const focus = this.deps.focus();
      let hasHostDrafts = false;
      for (const draft of ready) {
        if (draft.kind === "host_offline") {
          hasHostDrafts = true;
          continue;
        }
        // The person may have opened the thread, answered the approval or
        // switched the kind off while the permission query was pending.
        if (!enabledFor(draft.kind, settings) || alreadyVisible(draft, focus)) {
          this.takeQueued(draft);
          continue;
        }
        // Taken only now, at delivery: an `approval_resolved` that arrived
        // while this flush waited has already removed (or replaced) it.
        if (this.takeQueued(draft) === null) continue;
        this.show(draft);
      }
      if (hasHostDrafts) void this.flushHosts();
    } finally {
      this.flushing = false;
      this.schedule(retryAt);
    }
  }

  /**
   * Re-checks a due host alert's presence and shows it only while the host is
   * still away.
   *
   * Runs beside the thread drafts so a slow relay cannot delay an approval or
   * a finished turn that became due at the same moment. The alerts are taken
   * out of the queue before the request, so nothing re-arms a timer for them
   * while the answer is in flight.
   */
  private async flushHosts(): Promise<void> {
    if (this.hostFetching) return;
    this.hostFetching = true;
    try {
      const { ready } = dueNotifications(this.queue, this.now());
      const claimed: NotificationDraft[] = [];
      for (const draft of ready) {
        if (draft.kind !== "host_offline") continue;
        if (this.takeQueued(draft) !== null) claimed.push(draft);
      }
      if (claimed.length === 0) return;

      const fresh = await this.freshPresence();
      const settings = this.deps.settings();
      const focus = this.deps.focus();
      for (const draft of claimed) {
        if (!stillOffline(draft, fresh.presence, fresh.connection)) continue;
        if (!enabledFor(draft.kind, settings)) continue;
        if (alreadyVisible(draft, focus)) continue;
        this.show(draft);
      }
    } finally {
      this.hostFetching = false;
      this.schedule();
    }
  }

  /**
   * Removes a due draft from the queue at the moment it is delivered.
   *
   * The key alone is not enough: an answered approval, or a newer approval for
   * the same thread, can replace the entry while a flush waits for permission
   * or a presence answer. Matching the approval id keeps the replacement in
   * the queue and delivers nothing stale.
   */
  private takeQueued(draft: NotificationDraft): PendingNotification | null {
    const pending = this.queue[draft.key];
    if (!pending) return null;
    if (pending.approvalId !== draft.approvalId) return null;
    if (pending.dueAt > this.now()) return null;
    const next = { ...this.queue };
    delete next[draft.key];
    this.queue = next;
    if (draft.threadId && draft.approvalId) {
      const request = this.approvals.get(draft.threadId)?.get(draft.approvalId);
      if (request) request.draft = null;
    }
    return pending;
  }

  private show(draft: NotificationDraft): void {
    this.deps.channel.show({
      id: notificationId(draft.key),
      key: draft.key,
      title: draft.title,
      body: draft.body,
      threadId: draft.threadId,
    });
    if (!draft.threadId || !this.deps.channel.dismiss) return;
    const summary = this.deps.state().threads[draft.threadId];
    const since = summary ? latestOf(summary) : null;
    this.onScreen.set(draft.key, { threadId: draft.threadId, since });
  }

  /**
   * Takes away an alert whose thread was opened since, on any device. Only the
   * computer's own times are compared: a visit from before the alert, which a
   * late summary can bring, leaves it. So does the first summary of a thread
   * whose alert came before it: nothing says yet what that visit was before.
   */
  private dismissRead(): void {
    const threads = this.deps.state().threads;
    if (this.onScreen.size === 0 || threads === this.readFrom) return;
    this.readFrom = threads;
    for (const [key, { threadId, since }] of this.onScreen) {
      const summary = threads[threadId];
      if (!summary) continue;
      if (since === null) {
        this.onScreen.set(key, { threadId, since: latestOf(summary) });
        continue;
      }
      if (visitOf(summary) <= since) continue;
      this.onScreen.delete(key);
      this.deps.channel.dismiss?.(key);
    }
  }

  /**
   * Presence for a due host alert, fetched now rather than trusted from the
   * poll that queued it. A fetch that fails, or a client that disconnected
   * meanwhile, reports `null` so the alerts are dropped: a stale "offline"
   * message is worse than none.
   */
  private async freshPresence(): Promise<{
    presence: Record<string, HostState> | null;
    connection: ConnectionStatus;
  }> {
    const connection = this.deps.state().connection.status;
    if (connection !== "online") return { presence: null, connection };
    const remote = this.deps.remote();
    const client = this.deps.connectClient();
    if (remote.user === null || client === null) return { presence: null, connection };
    let answer: { supported: boolean; machines: MachineSummary[] };
    try {
      answer = await client.linkedMachines();
    } catch {
      return {
        presence: null,
        connection: this.deps.state().connection.status,
      };
    }
    const after = this.deps.state().connection.status;
    if (after !== "online") return { presence: null, connection: after };
    this.linkedSupported = answer.supported;
    this.machines = answer.supported ? answer.machines : null;
    return { presence: this.presenceSnapshot(), connection: after };
  }

  private queueDraft(draft: NotificationDraft | null): void {
    if (!draft) return;
    if (!enabledFor(draft.kind, this.deps.settings())) return;
    this.queue = enqueue(this.queue, draft, this.now());
    this.schedule();
  }

  private handleEnvelope(envelope: EventEnvelope): void {
    const { event } = envelope;

    // Only this watcher's own gap is news. The client has already removed
    // sequences seen before the drop. A saved cursor on first load is history.
    if ("thread_id" in event && event.thread_id) {
      const { machine } = splitThreadId(event.thread_id);
      const session = this.sessions.get(machine);
      if (session && !session.online) {
        // Events can precede online. A changed journal must reset before them.
        for (const { key, journalId } of this.deps.sources()) {
          if (key !== machine || journalId === session.journalId) continue;
          this.resetBaseline(key);
          Object.assign(session, { journalId, resumed: false, awaitingList: "seed" });
        }
      }
      if (envelope.replayed && session?.resumed) envelope = { seq: envelope.seq, event };
    }
    if (event.type === "error" && !isLegacyHookNotice(event)) {
      this.memory.rememberError(event.thread_id, event.message, this.now());
    }
    if (event.type === "turn_started") {
      this.memory.startTurn(event.thread_id);
      this.retainTurnApprovals(event.thread_id, event.turn_id);
      // Only this same turn starting is news that erases its own pending
      // failure. A queued turn starts with a new id; waiting for the summary
      // must not be cancelled by the turn behind it.
      if (this.pendingFailures.get(event.thread_id)?.turnId === event.turn_id) {
        this.pendingFailures.delete(event.thread_id);
      }
    }
    if (event.type === "turn_completed") {
      this.memory.completeTurn(
        event.thread_id,
        event.turn_id,
        event.status,
        this.now(),
        !envelope.replayed,
      );
      // The completion is the turn's own outcome, wherever the tab sits. A
      // person who already moved a running thread to Done still needs to hear
      // that its turn failed; the summary may never raise `needs_attention`
      // there, so placement must not be the thing that decides this.
      if (!envelope.replayed) {
        const threadId = event.thread_id;
        if (event.status === "failed" && !this.summaryKnown(threadId)) {
          // A failure can arrive before any summary names its thread. Keep the
          // outcome by turn id: if it turns out to be a subagent child, the
          // parent already mirrors the moment and there must be no alert, but
          // a queued turn starting meanwhile must not lose the failure.
          const lastTurn = this.memory.lastTurn(threadId);
          if (lastTurn !== null) {
            this.pendingFailures.set(threadId, { turnId: event.turn_id, lastTurn });
          }
        } else {
          this.announceOutcomeFailure(threadId);
        }
      }
    }

    if (event.type === "thread_upserted") {
      const deferredFailure = this.pendingFailures.get(event.thread_id) ?? null;
      this.pendingFailures.delete(event.thread_id);
      if (event.parent_thread_id) {
        // An approval can arrive before the summary that names the child. The
        // parent mirrors it, so withdraw the queued child draft now.
        this.childThreads.add(event.thread_id);
        this.approvals.delete(event.thread_id);
        this.queue = dropThreadApproval(this.queue, event.thread_id);
        this.schedule();
      } else {
        this.childThreads.delete(event.thread_id);
      }
      const previous = this.streamed.get(event.thread_id) ?? this.listed.get(event.thread_id);
      if (event.active_turn_id && event.active_turn_id !== previous?.active_turn_id) {
        this.retainTurnApprovals(event.thread_id, event.active_turn_id);
      }
      const transition = finishedTransition(previous, event);
      this.streamed.set(event.thread_id, baselineOf(event));
      if (deferredFailure !== null && !event.parent_thread_id) {
        // The summary is the first thing to name this thread. It is not a
        // child, so its live failure still needs the person, even when a
        // queued turn started in the meantime.
        this.announceOutcomeFailure(event.thread_id, {
          lastTurn: deferredFailure.lastTurn,
          title: event.title,
        });
      }
      if (envelope.replayed) return;
      const liveCompletion = this.memory.hasLiveCompletion(event.thread_id);
      const draft = finishedDraft(previous, event, {
        settings: this.deps.settings(),
        focus: this.deps.focus(),
        lastTurn: this.memory.lastTurn(event.thread_id),
        announcedFailure: this.memory.failureAnnounced(event.thread_id),
        liveCompletion,
        // A Done that another client placed by hand is a placement, not a
        // completion, even while this client still remembers a live one.
        placedByUser: event.placed_by_user,
      });
      // One live completion explains one transition, even when the person is
      // already looking at the thread or the switch is off, so a later manual
      // trip back to Done cannot reuse it.
      if (transition !== null && liveCompletion) this.memory.announceFinished(event.thread_id);
      this.queueDraft(draft);
      if (draft !== null && transition === "failure") {
        this.memory.announceFailure(event.thread_id);
      }
      return;
    }

    if (event.type === "approval_resolved") {
      const { thread_id: id, approval_id: approvalId } = event;
      this.approvals.get(id)?.delete(approvalId);
      this.queue = dropResolvedApproval(this.queue, id, approvalId);
      this.restoreApproval(id);
      return;
    }

    if (event.type !== "approval_requested") return;
    const { thread_id: id, approval_id: approvalId } = event;
    const outstanding = this.approvals.get(id) ?? new Map<string, OutstandingApproval>();
    if (outstanding.has(approvalId)) return;
    const threads = this.deps.state().threads;
    const draft = draftForEnvelope(envelope, {
      threads,
      settings: this.deps.settings(),
      focus: this.deps.focus(),
      childThread: this.childThreads.has(id) || threads[id]?.parent_thread_id != null,
    });
    outstanding.set(approvalId, {
      turnId: event.subagent_id == null ? event.turn_id : null,
      draft,
    });
    this.approvals.set(id, outstanding);
    this.queueDraft(draft);
  }

  /** A skipped replay may omit the resolutions from the previous turn. */
  private retainTurnApprovals(id: ThreadId, turnId: TurnId | undefined): void {
    // A list-only draft has no request id. Its turn is the summary that queued it.
    const pending = this.queue[threadKey(id)];
    if (
      pending?.kind === "approval" &&
      pending.approvalId === undefined &&
      this.streamed.get(id)?.active_turn_id !== turnId
    ) {
      this.queue = dropThreadApproval(this.queue, id);
      this.schedule();
    }
    const outstanding = this.approvals.get(id);
    if (!outstanding) return;
    const before = outstanding.size;
    for (const [approvalId, request] of outstanding) {
      if (request.turnId === null || request.turnId === turnId) continue;
      outstanding.delete(approvalId);
      this.queue = dropResolvedApproval(this.queue, id, approvalId);
    }
    if (outstanding.size !== before) this.restoreApproval(id);
  }

  /** A withdrawn draft may have displaced another request before either was shown. */
  private restoreApproval(id: ThreadId): void {
    this.schedule();
    const outstanding = this.approvals.get(id);
    if (!outstanding) return;
    if (outstanding.size === 0) this.approvals.delete(id);
    if (this.queue[threadKey(id)]) return;
    for (const { draft } of outstanding.values()) {
      if (!draft) continue;
      this.queueDraft(draft);
      break;
    }
  }

  /** Whether a summary (live or listed) already names this thread. */
  private summaryKnown(threadId: ThreadId): boolean {
    return (
      this.childThreads.has(threadId) ||
      this.deps.state().threads[threadId] !== undefined ||
      this.streamed.has(threadId) ||
      this.listed.has(threadId)
    );
  }

  /** Queues a live failure outcome once the thread is known not to be a child. */
  private announceOutcomeFailure(
    threadId: ThreadId,
    options: { lastTurn?: LastTurn; title?: string } = {},
  ): void {
    const isChild =
      this.childThreads.has(threadId) ||
      this.deps.state().threads[threadId]?.parent_thread_id != null;
    const failed = failedOutcomeDraft(threadId, {
      threads: this.deps.state().threads,
      settings: this.deps.settings(),
      focus: this.deps.focus(),
      lastTurn: options.lastTurn ?? this.memory.lastTurn(threadId),
      announcedFailure: this.memory.failureAnnounced(threadId),
      childThread: isChild,
      ...(options.title === undefined ? {} : { title: options.title }),
    });
    if (failed !== null) {
      // The outcome was the announcement: a later Done summary for the
      // same turn has nothing left to say. Only the turn this memory still
      // holds may be marked: a queued turn's `turn_started` already cleared
      // the live completion, and marking it would silence that turn's own
      // failure later.
      const sameTurn = this.memory.hasLiveCompletion(threadId);
      this.memory.announceFinished(threadId);
      if (sameTurn) this.memory.announceFailure(threadId);
    }
    this.queueDraft(failed);
  }

  /** The current host snapshot, in the same shape the sidebar's rows use. */
  private presenceSnapshot(): Record<string, HostState> | null {
    const state = this.deps.state();
    const remote = this.deps.remote();
    if (!this.linkedAvailable()) return null;
    return hostPresence({
      connection: state.connection.status,
      signedIn: remote.user !== null,
      // Only machines this device is linked to are watched. Connect's unflagged
      // list is every machine on the account, and this device cannot see the
      // others' hosts.
      machines: this.machines ?? remote.linkedMachines,
      connectedMachineId: connectedMachineId(state, remote),
      localHostName: state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
    });
  }

  /** Whether the relay said it filtered `?linked=true` for this device. */
  private linkedAvailable(): boolean {
    return this.linkedSupported ?? this.deps.remote().linkedSupported ?? false;
  }

  /** Whether this session has the relay presence that makes the row meaningful. */
  private relayPresenceAvailable(): boolean {
    const remote = this.deps.remote();
    return (
      remote.user !== null &&
      this.linkedAvailable() &&
      (this.machines ?? remote.linkedMachines).length > 0
    );
  }

  /**
   * Adopts summaries that arrived through a list response, not an event.
   *
   * `start()` runs before the first thread list loads, so without this a
   * thread that was already Done at startup would look brand new when it later
   * finished a turn, and its first transition would be ignored. A thread's
   * first listed placement is kept: later list ticks never replace it, because
   * a reply can outrun the stream with a Done that the live upsert is about to
   * explain. The stream's own summaries live in `streamed` and always win.
   */
  private seedListed(): void {
    // A live token changes a log, never the thread map, so most store changes
    // have nothing new to seed.
    const threads = this.deps.state().threads;
    if (threads === this.seededFrom) return;
    this.seededFrom = threads;
    this.seedWalks += 1;
    for (const [threadId, summary] of Object.entries(threads)) {
      if (this.listed.has(threadId)) continue;
      this.listed.set(threadId, baselineOf(summary));
    }
  }

  /** A focus change never changes which journal owns a scoped thread. */
  private resetBaseline(key: MachineKey | null): void {
    const ids = new Set([
      ...this.listed.keys(),
      ...this.streamed.keys(),
      ...this.pendingFailures.keys(),
      ...this.approvals.keys(),
    ]);
    for (const id of ids) {
      if (splitThreadId(id).machine !== key) continue;
      this.streamed.delete(id);
      this.listed.delete(id);
      this.pendingFailures.delete(id);
      this.approvals.delete(id);
      this.childThreads.delete(id);
      this.memory.startTurn(id);
      delete this.queue[threadKey(id)];
    }
  }

  /** The replay arrives before online, so the drop itself marks the gap as news. */
  private updateSessions(starting = false): void {
    const gone = new Set(this.sessions.keys());
    for (const source of this.deps.sources()) {
      const { key, journalId, status, lastSyncAt } = source;
      gone.delete(key);
      const session = this.sessions.get(key);
      if (status !== "online") {
        if (session?.online) {
          session.online = false;
          session.resumed = true;
        }
        continue;
      }
      if (!session || session.journalId !== journalId) {
        if (session) this.resetBaseline(key);
        this.sessions.set(key, {
          journalId,
          online: true,
          resumed: false,
          // A watcher mounted on an already live list has its baseline.
          awaitingList: starting && lastSyncAt !== null && !source.cached ? null : "seed",
          lastSyncAt,
        });
        continue;
      }
      if (!session.online) {
        session.online = true;
        session.awaitingList ??= "resume";
      }
      if (
        session.awaitingList &&
        !source.cached &&
        lastSyncAt !== null &&
        session.lastSyncAt !== lastSyncAt
      ) {
        // A warm resume advances lastSyncAt without replacing the map. Its
        // on-screen rows can still be a frame behind the replay just heard.
        if (this.seededFrom !== this.deps.state().threads) {
          if (session.awaitingList === "resume") this.catchUpList(key);
          else {
            // The first live list replaces any saved rows silently. seedListed
            // runs next and leaves newer summaries in streamed in charge.
            for (const id of this.listed.keys()) {
              if (splitThreadId(id).machine === key) this.listed.delete(id);
            }
          }
        }
        session.awaitingList = null;
      }
      session.lastSyncAt = lastSyncAt;
    }
    for (const key of gone) {
      this.sessions.delete(key);
      this.resetBaseline(key);
    }
  }

  /** A large gap can be replaced by a list instead of events. Compare only
   * the first sync after reconnect. Routine reads can outrun live events. */
  private catchUpList(key: MachineKey | null): void {
    const threads = this.deps.state().threads;
    // A skipped gap can include resolutions. The list carries no ids, but
    // once work resumes none of the remembered requests can still be due.
    const pending = new Set(this.approvals.keys());
    for (const draft of Object.values(this.queue)) {
      if (draft.kind === "approval" && draft.threadId) pending.add(draft.threadId);
    }
    for (const id of pending) {
      if (splitThreadId(id).machine !== key) continue;
      const summary = threads[id];
      if (summary?.agent_state === "awaiting_approval" && !summary.parent_thread_id) {
        // A subagent can keep the parent waiting after its own turn ends.
        // An absent id only proves a turn ended if we previously knew its id.
        const previous = this.streamed.get(id) ?? this.listed.get(id);
        if (summary.active_turn_id || previous?.active_turn_id) {
          this.retainTurnApprovals(id, summary.active_turn_id);
        }
        continue;
      }
      this.approvals.delete(id);
      this.queue = dropThreadApproval(this.queue, id);
    }
    for (const [id, summary] of Object.entries(threads)) {
      if (splitThreadId(id).machine !== key) continue;
      const previous = this.streamed.get(id) ?? this.listed.get(id);
      if (!previous) continue;
      // A skipped replay can hide the start or end of a turn.
      const turnChanged = summary.active_turn_id !== previous.active_turn_id;
      if (
        turnChanged &&
        summary.active_turn_id &&
        !this.memory.lastTurn(id, summary.active_turn_id)
      ) {
        this.memory.startTurn(id);
      }
      this.streamed.set(id, baselineOf(summary));
      if (summary.parent_thread_id || summary.side_chat_of) continue;
      if (summary.agent_state === "awaiting_approval") {
        if (
          (turnChanged || previous.agent_state !== "awaiting_approval") &&
          !this.approvals.has(id)
        ) {
          const draft: NotificationDraft = {
            key: threadKey(id),
            kind: "approval",
            title: summary.title,
            threadId: id,
            body: approvalBody("permission", ""),
          };
          if (!alreadyVisible(draft, this.deps.focus())) this.queueDraft(draft);
        }
        continue;
      }
      if (!finishedTransition(previous, summary)) continue;
      // During the Working grace the active id can already be gone. Only
      // an unconsumed completion can explain that transition without an id.
      const lastTurn =
        previous.active_turn_id || this.memory.hasLiveCompletion(id)
          ? this.memory.lastTurn(id, previous.active_turn_id)
          : null;
      const draft = finishedDraft(previous, summary, {
        settings: this.deps.settings(),
        focus: this.deps.focus(),
        lastTurn,
        catchUp: true,
        placedByUser: summary.placed_by_user,
        announcedFailure: this.memory.failureAnnounced(id),
      });
      this.memory.announceFinished(id);
      if (draft && summary.agent_state === "error") this.memory.announceFailure(id);
      this.queueDraft(draft);
    }
  }

  /**
   * Queues a deferred failure once a list snapshot names its thread.
   *
   * A child's failure is cancelled rather than announced: its parent mirrors
   * the moment.
   */
  private resolvePendingFailures(): void {
    if (this.pendingFailures.size === 0) return;
    const threads = this.deps.state().threads;
    for (const [threadId, deferred] of [...this.pendingFailures]) {
      const summary = threads[threadId];
      if (!summary) continue;
      this.pendingFailures.delete(threadId);
      if (summary.parent_thread_id == null) {
        this.announceOutcomeFailure(threadId, {
          lastTurn: deferred.lastTurn,
          title: summary.title,
        });
      }
    }
  }

  private onStoreChange(): void {
    this.updateSessions();
    this.seedListed();
    this.resolvePendingFailures();
    this.dismissRead();
    this.evaluateHosts();
  }

  private evaluateHosts(): void {
    if (!this.deps.settings().hostOffline || !this.relayPresenceAvailable()) {
      this.hosts = null;
      return;
    }
    const next = this.presenceSnapshot();
    if (next === null) {
      this.hosts = null;
      return;
    }
    if (this.hosts !== null) {
      for (const draft of offlineTransitions(this.hosts, next, this.deps.focus())) {
        this.queueDraft(draft);
      }
    }
    this.hosts = next;
  }
}

/**
 * The machine the live transport is actually reaching.
 *
 * A relay link with no recorded machine cannot say which one it reached: the
 * account's device rows are this UI's own registrations, not the peer, so they
 * never stand in. A direct socket reaches exactly the daemon that answered
 * `hello`, and that daemon reports the connect machine it owns from its own
 * signed-in session (`daemon_machine_id`). That verified id is what keeps all
 * of the machine's hosts online, WSL siblings included. `null` (no active
 * link, a signed-out daemon or an older daemon) leaves the local host name as
 * the only fallback, narrowed to the one host it names.
 */
export function connectedMachineId(
  state: Pick<RuntimeState, "connection" | "daemonMachineId">,
  remote: Pick<RuntimeRemote, "activeMachineId" | "device">,
): string | null {
  if (remote.activeMachineId !== null) return remote.activeMachineId;
  // `remote.device` is deliberately ignored: it is this UI's own device, and
  // its `machine_id` (if any) names a different thing from the peer.
  if (state.connection.transport === "relay") return null;
  return state.daemonMachineId;
}

/**
 * An event with its thread named the way the notifier names it: scoped with
 * the computer it came from (ADR-115).
 */
export function scopeEnvelope(envelope: EventEnvelope, key: MachineKey): EventEnvelope {
  const event = envelope.event;
  if (!("thread_id" in event) || typeof event.thread_id !== "string") return envelope;
  const scoped: Record<string, unknown> = {
    ...event,
    thread_id: scopedThreadId(key, event.thread_id),
  };
  if ("parent_thread_id" in event && typeof event.parent_thread_id === "string") {
    scoped.parent_thread_id = scopedThreadId(key, event.parent_thread_id);
  }
  if ("side_chat_of" in event && typeof event.side_chat_of === "string") {
    scoped.side_chat_of = scopedThreadId(key, event.side_chat_of);
  }
  return { ...envelope, event: scoped as Event };
}

function focusSnapshot(): FocusSnapshot {
  const state = getState();
  return {
    windowFocused: typeof document === "undefined" ? true : document.hasFocus(),
    openThreadId:
      state.ui.route.kind === "thread"
        ? stableThreadId(state.ui.route.threadId, state.focus)
        : null,
    openSideChatId: visibleSideChat(),
    connection: state.connection.status,
  };
}

let current: NotificationRuntime | null = null;

/**
 * Starts the watcher; safe to call more than once.
 *
 * `App` calls it on mount. The run stays alive for the life of the page: the
 * connection can drop and return, and the same queue keeps its place.
 */
export function startNotifications(): void {
  if (current) return;
  const channel = notificationChannel();
  if (!channel) return;

  // Every connected computer's threads, under ids that stay the same
  // whichever computer is in front (ADR-115): a thread that needs you on
  // another computer is announced, and its notification opens it there.
  const runtime = new NotificationRuntime({
    channel,
    state: () => {
      const state = getState();
      return { ...state, threads: everyThreadScoped(state) };
    },
    *sources() {
      const state = getState();
      for (const key of connectedMachines(state)) {
        const slice = key === state.focus ? state : state.elsewhere[key];
        if (!slice) continue;
        yield {
          key,
          journalId: clientFor(key)?.cursor().journalId ?? slice.daemonMachineId,
          status: slice.connection.status,
          lastSyncAt: slice.lastSyncAt,
          cached: slice.savedData != null,
        };
      }
    },
    remote: () => getRemoteState(),
    onEvent: (listener) =>
      onAnyMachineEvent((envelope, key) => listener(scopeEnvelope(envelope, key))),
    onStateChange: (listener) => store.subscribe(listener),
    onRemoteChange: (listener) => remoteStore.subscribe(listener),
    onManualPlacement: (listener) =>
      onManualPlacement((threadId) => listener(stableThreadId(threadId, getState().focus))),
    openThread: openThreadOrSideChat,
    refreshHosts,
    connectClient: currentConnectClient,
    settings: getNotificationSettings,
    focus: focusSnapshot,
  });
  runtime.start();
  current = runtime;

  if (typeof window !== "undefined") {
    const poll = () => void runtime.pollHosts();
    const hostTimer = window.setInterval(poll, HOST_POLL_MS);
    window.setTimeout(poll, 3_000);
    // Do not leave a timer behind when the page unloads in a test harness.
    window.addEventListener("pagehide", () => window.clearInterval(hostTimer), { once: true });
  }
}
