import { toast } from "sonner";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, ThreadSummary } from "@/gen";

const fake = vi.hoisted(() => {
  const response: { current: unknown } = { current: null };
  const request = vi.fn(async (_request: unknown, _options?: unknown) => response.current);
  // The connection hooks `startConnection` registers; a test fires `ready`.
  const ready: { current: ((info: unknown) => void) | null } = { current: null };
  const client = {
    request,
    onStatus: () => () => undefined,
    onEvent: () => () => undefined,
    onReady: (listener: (info: unknown) => void) => {
      ready.current = listener;
      return () => undefined;
    },
    onHostUpdateAvailable: () => () => undefined,
    onHostLoad: () => () => undefined,
    onThreadGroupsChanged: () => () => undefined,
    onMachineAppearance: () => () => undefined,
    start: () => undefined,
    stop: () => undefined,
    seedCursor: () => undefined,
    // The threads each subscribe names (ADR-114); these tests do not read it.
    followThreads: () => undefined,
    cursor: () => ({ journalId: null, seq: 0 }),
    // Whether the daemon deduplicates a resent message (ADR-093).
    clientMessageIds: true,
    // Whether it compares the version of a queued message (ADR-325).
    queueRevisions: false,
    // Which computer the connection reached, as the real client numbers them.
    computer: 1,
    // Which run of its daemon answers, and the runs it goes on from (ADR-321).
    history: "run_1",
    goesOn: [] as string[],
    tellsRuns: true,
    goesOnFrom(run?: string): boolean {
      return run === this.history || this.goesOn.includes(run ?? "");
    },
    // Whether the daemon reads a thread's newest turns first (ADR-229).
    threadTail: false,
  };
  // The rein-connect machine in use, as `features/remote/active` reads it.
  const active: { current: { machineId: string } | null } = { current: null };
  /** How much the person has typed, as `lib/personInput` counts it in a browser. */
  const typed = { count: 0 };
  return { response, request, ready, client, active, typed };
});

vi.mock("@/lib/personInput", () => ({
  pressCount: () => fake.typed.count,
  typedCount: () => fake.typed.count,
}));

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ remote: fake.active.current !== null }),
}));

vi.mock("@/features/remote/active", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/remote/active")>()),
  readActiveRemote: () => fake.active.current,
}));

// No other window has these replies; `appStore.heldReplies.test.ts` has two.
vi.mock("./cache/keptWork", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./cache/keptWork")>()),
  mayReplyGo: async () => "mine",
  unclaimReply: async () => undefined,
}));

import { onManualPlacement } from "@/features/notifications/placement";
import { sideChatsOf } from "@/features/sideChats/sideChats";
import { setConfirmUnpin } from "@/features/threads/settings";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import type { EventEnvelope } from "@/lib/client/types";
import { drafts, flushDrafts, readThreadDraft } from "@/lib/drafts";
import { publishHostSwitches } from "@/lib/host-switch";
import { setLocalePreference } from "@/lib/i18n";
import { inboxForState, threadSection } from "@/lib/inbox";
import { buildListItems, planDrop, resolveDropTarget } from "@/lib/threadDrop";
import { currentUndoNotice, resetThreadUndo, undoLatestThreadAction } from "@/lib/threadUndo";
import { longThreadEvents } from "@/test/longThread";
import { clearToasts, lastToast, shownToasts, toastsOnScreen } from "@/test/toasts";
import {
  applyEvent,
  archiveThread,
  createThread,
  discardUnsentMessage,
  dropThread,
  editQueuedMessage,
  enqueueEventForTests,
  fixedThreadId,
  flushEvents,
  forkThread,
  getState,
  interruptThread,
  loadEarlierTurns,
  loadEarlierUntil,
  loadThread,
  loadThreadQueue,
  loadThreads,
  moveContext,
  moveQueuedMessage,
  moveThread,
  navigate,
  noticeRewindFallback,
  OUTBOX_GIVE_UP_MS,
  OUTBOX_MAX_PER_THREAD,
  OUTBOX_RETRY_PAUSE_MS,
  onConnectionReady,
  openedThreadsForTests,
  openNewThread,
  openThread,
  pinThread,
  planRewind,
  removeQueuedMessage,
  requestUnpin,
  resetOutboxForTests,
  respondApproval,
  restartConnection,
  restoreHeldReplies,
  retryUnsentMessage,
  rewindThread,
  runBulkThreadAction,
  sendMessage,
  sendQueuedNow,
  setKeptLogsBudgetForTests,
  setThreadAutoSettle,
  settleThread,
  settleThreads,
  setView,
  snoozeThread,
  startConnection,
  startThread,
  steerOldestQueued,
  steerQueuedMessage,
  store,
  summaryAfter,
  syncQueueWithSummary,
  TAIL_TURNS,
  threadArrangeSupported,
  threadTarget,
  togglePin,
  toggleSettle,
  unarchiveThread,
  unpinThread,
  unsettleThread,
  WORKTREE_START_TIMEOUT_MS,
} from "./appStore";
import { readAllHeldReplies, setHeldReplyStorageForTests } from "./heldReplies";
import { mergedRows } from "./machines";
import { createThreadLog, foldEvents } from "./projection";
import { refusedSend } from "./refusedSends";

function hostSummary(hostId: string): HostSummary {
  return {
    host_id: hostId,
    name: hostId,
    platform: "linux",
    online: true,
    last_seen: "2026-01-01T00:00:00.000Z",
    harnesses: ["claude_code"],
    latency_ms: null,
    path: null,
    enabled: true,
  };
}

function threadSummary(input: { threadId: string; host: string }): ThreadSummary {
  return {
    thread_id: input.threadId,
    parent_thread_id: null,
    host: input.host,
    harness: "claude_code",
    title: input.threadId,
    workspace_path: "~/code",
    model: "claude-sonnet-4-5",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
  };
}

function seedHosts(hostIds: string[]): void {
  const state = getState();
  store.setState({
    ...state,
    hosts: Object.fromEntries(hostIds.map((hostId) => [hostId, hostSummary(hostId)])),
    threads: {},
  });
}

describe("loadThreads", () => {
  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockClear();
    seedHosts([]);
  });

  it("lists the daemon's root threads and asks for no children", async () => {
    seedHosts(["load_host_a"]);
    fake.response.current = {
      type: "threads",
      threads: [threadSummary({ threadId: "load_thread", host: "load_host_a" })],
    };

    await loadThreads();

    const request = fake.request.mock.calls[0]?.[0] as
      | { type: string; filter: { include_children: boolean } }
      | undefined;
    expect(request?.type).toBe("list_threads");
    expect(request?.filter.include_children).toBe(false);
    expect(Object.keys(getState().threads)).toEqual(["load_thread"]);
  });

  it("keeps side chats after a reload so their panel and links still find them", async () => {
    seedHosts(["load_host_side"]);
    const parent = threadSummary({ threadId: "side_parent", host: "load_host_side" });
    const side = {
      ...threadSummary({ threadId: "side_child", host: "load_host_side" }),
      side_chat_of: "side_parent",
    };
    fake.response.current = { type: "threads", threads: [parent, side] };

    await loadThreads();

    const request = fake.request.mock.calls[0]?.[0] as
      | { filter: { include_children: boolean; include_side_chats: boolean } }
      | undefined;
    expect(request?.filter.include_side_chats).toBe(true);
    expect(request?.filter.include_children).toBe(false);
    expect(sideChatsOf(getState().threads, "side_parent").map((t) => t.thread_id)).toEqual([
      "side_child",
    ]);
    // A link straight to the side chat resolves to it, not "Thread not found".
    expect(getState().threads.side_child?.side_chat_of).toBe("side_parent");
  });

  it("never deletes drafts while loading the thread list", async () => {
    seedHosts(["load_host_b"]);
    drafts.writeThreadDraft("load_host_b", "not_in_the_list", "still unsent");
    drafts.writeThreadDraft("load_host_other", "another_machine", "keep for later");
    flushDrafts();
    fake.response.current = { type: "threads", threads: [] };

    await loadThreads();

    expect(readThreadDraft("load_host_b", "not_in_the_list")).toBe("still unsent");
    expect(readThreadDraft("load_host_other", "another_machine")).toBe("keep for later");
  });

  function upsert(seq: number, summary: ThreadSummary): EventEnvelope {
    return { seq, event: { type: "thread_upserted", ...summary } };
  }

  it("keeps a row from an event newer than the list's head (ADR-204)", async () => {
    seedHosts(["head_host"]);
    const working = {
      ...threadSummary({ threadId: "head_done", host: "head_host" }),
      agent_state: "thinking" as const,
    };
    const done = { ...working, agent_state: "idle" as const, title: "finished" };
    // The turn finished at seq 12, while the daemon read its list at head 10.
    store.setState(applyEvent(getState(), upsert(12, done)));
    // A thread started after the read is not in the list; one folded before
    // the head that the list leaves out is gone.
    const started = threadSummary({ threadId: "head_new", host: "head_host" });
    store.setState(applyEvent(getState(), upsert(11, started)));
    const gone = threadSummary({ threadId: "head_gone", host: "head_host" });
    store.setState(applyEvent(getState(), upsert(5, gone)));
    fake.response.current = { type: "threads", threads: [working], head_seq: 10 };

    await loadThreads();

    const threads = getState().threads;
    expect(threads.head_done?.agent_state).toBe("idle");
    expect(threads.head_done?.title).toBe("finished");
    expect(threads.head_new).toBeDefined();
    expect(threads.head_gone).toBeUndefined();
  });

  it("folds events that arrived before the list first, so the list's newer copy wins", async () => {
    seedHosts(["head_queue_host"]);
    const older = threadSummary({ threadId: "head_queued", host: "head_queue_host" });
    const newer = { ...older, title: "renamed at seq 9" };
    // An upsert at seq 8 arrived but is not folded yet; the list read at
    // head 9 already has the rename.
    enqueueEventForTests(upsert(8, older));
    fake.response.current = { type: "threads", threads: [newer], head_seq: 9 };

    await loadThreads();
    flushEvents();

    expect(getState().threads.head_queued?.title).toBe("renamed at seq 9");
  });

  it("keeps every row object, and the map, when a reload changed nothing (ADR-204)", async () => {
    seedHosts(["same_host"]);
    const listed = [
      {
        ...threadSummary({ threadId: "same_a", host: "same_host" }),
        limit: {
          harness: "claude_code" as const,
          reset_at: "2026-01-01T05:00:00.000Z",
          message: "Usage limit reached",
        },
      },
      threadSummary({ threadId: "same_b", host: "same_host" }),
    ];
    fake.response.current = { type: "threads", threads: listed, head_seq: 3 };
    await loadThreads();
    const first = getState().threads;
    const rowA = first.same_a;

    // The same data again, as new objects off the wire.
    fake.response.current = {
      type: "threads",
      threads: JSON.parse(JSON.stringify(listed)) as ThreadSummary[],
      head_seq: 3,
    };
    await loadThreads();
    expect(getState().threads).toBe(first);
    expect(getState().threads.same_a).toBe(rowA);

    // A nested change replaces that row only.
    const changed = JSON.parse(JSON.stringify(listed)) as ThreadSummary[];
    const limit = changed[0]?.limit;
    if (limit) limit.reset_at = "2026-01-01T06:00:00.000Z";
    fake.response.current = { type: "threads", threads: changed, head_seq: 3 };
    await loadThreads();
    expect(getState().threads).not.toBe(first);
    expect(getState().threads.same_a).not.toBe(rowA);
    expect(getState().threads.same_b).toBe(first.same_b);
  });

  it("takes an older daemon's list as it is", async () => {
    seedHosts(["old_host"]);
    const listed = threadSummary({ threadId: "old_row", host: "old_host" });
    store.setState(applyEvent(getState(), upsert(50, { ...listed, title: "live" })));
    fake.response.current = { type: "threads", threads: [listed] };

    await loadThreads();

    expect(getState().threads.old_row?.title).toBe("old_row");
  });
});

describe("loadThread", () => {
  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockReset();
    seedHosts([]);
  });

  it("follows the daemon's replay pages until there is no more", async () => {
    const summary = threadSummary({ threadId: "page_thread", host: "page_host" });
    const message = (seq: number, text: string) => ({
      seq,
      event: {
        type: "item_completed",
        thread_id: "page_thread",
        turn_id: `turn-${seq}`,
        item: {
          kind: "message",
          item_id: `item-${seq}`,
          role: "user",
          text,
          attachments: [],
        },
      },
    });
    fake.request
      .mockResolvedValueOnce({
        type: "thread",
        summary,
        events: [message(1, "first page")],
        next_seq: 1,
        more: true,
      })
      .mockResolvedValueOnce({
        type: "thread",
        summary,
        events: [message(2, "second page")],
        next_seq: 2,
        more: false,
      });

    await loadThread("page_thread", 0);

    expect(fake.request).toHaveBeenCalledTimes(2);
    const second = fake.request.mock.calls[1]?.[0] as { since_seq: number } | undefined;
    expect(second?.since_seq).toBe(1);
    const log = getState().logs.page_thread;
    expect(log?.nextSeq).toBe(2);
    expect(log?.loaded).toBe(true);
    const texts = (log?.turns ?? [])
      .flatMap((turn) => turn.items)
      .flatMap((item) => (item.kind === "message" ? [item.text] : []));
    expect(texts).toEqual(["first page", "second page"]);
  });

  it("shows a send accepted during a rebuild once, not again below the transcript", async () => {
    const threadId = "rebuilt_thread";
    const summary = threadSummary({ threadId, host: "page_host" });
    const sent = {
      seq: 4,
      event: {
        type: "item_completed",
        thread_id: threadId,
        turn_id: "turn-4",
        item: {
          kind: "message",
          item_id: "item_client_sent",
          role: "user",
          text: "ship it",
          attachments: [],
        },
      },
    };
    // On screen: the accepted send, and its live event held during the load.
    store.setState({
      ...getState(),
      logs: {
        ...getState().logs,
        [threadId]: {
          ...createThreadLog(),
          loaded: true,
          pending: [
            {
              id: "item_client_sent",
              text: "ship it",
              attachments: [],
              at: "2026-12-19T10:00:00.000Z",
              sending: false,
            },
          ],
          held: [sent as never],
        },
      },
    });
    // The page already carries the journaled message.
    fake.request.mockResolvedValueOnce({
      type: "thread",
      summary,
      events: [sent],
      next_seq: 4,
      more: false,
    });

    await loadThread(threadId, 0, { fresh: true });

    const log = getState().logs[threadId];
    expect(log?.pending).toEqual([]);
    const copies = (log?.turns ?? [])
      .flatMap((turn) => turn.items)
      .filter((item) => item.kind === "message" && item.text === "ship it");
    expect(copies).toHaveLength(1);
  });
});

describe("a create reply and a generated title in either order", () => {
  const created = { ...threadSummary({ threadId: "th_race", host: "host_race" }) };
  created.title = "Fix the build";

  function generatedUpsert() {
    return {
      seq: 9,
      event: {
        type: "thread_upserted" as const,
        ...threadSummary({ threadId: "th_race", host: "host_race" }),
        title: "Generated title",
      },
    };
  }

  function createInput() {
    return {
      host: "host_race" as never,
      harness: "claude_code" as const,
      workspacePath: "~/code",
      model: "claude-sonnet-4-5",
      prompt: "Fix the build",
    };
  }

  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockClear();
    seedHosts(["host_race"]);
  });

  it("keeps the upsert when the generated title was projected first", async () => {
    // The event wins the race and is projected before the reply arrives.
    store.setState(applyEvent(getState(), generatedUpsert()));
    fake.response.current = {
      type: "thread_created",
      thread_id: "th_race",
      turn_id: "turn_race",
      summary: created,
    };

    await createThread(createInput());

    expect(getState().threads.th_race?.title).toBe("Generated title");
  });

  it("lets the upsert replace the create reply when it arrives second", async () => {
    fake.response.current = {
      type: "thread_created",
      thread_id: "th_race",
      turn_id: "turn_race",
      summary: created,
    };

    await createThread(createInput());
    expect(getState().threads.th_race?.title).toBe("Fix the build");

    store.setState(applyEvent(getState(), generatedUpsert()));
    expect(getState().threads.th_race?.title).toBe("Generated title");
  });
});

describe("createThread draft handoff", () => {
  beforeEach(() => {
    fake.request.mockClear();
    fake.response.current = null;
    seedHosts(["handoff_host"]);
  });
  afterEach(() => setLocalePreference("en"));

  it("moves the temporary thread's draft to the id the daemon returns", async () => {
    const realId = "thread_after_create";
    fake.response.current = {
      type: "thread_created",
      thread_id: realId,
      summary: threadSummary({ threadId: realId, host: "handoff_host" }),
    };

    const created = createThread({
      host: "handoff_host",
      harness: "claude_code",
      workspacePath: "~/code",
      model: "claude-sonnet-4-5",
      prompt: "start this",
    });
    const tempId = getState().pendingCreates[0]?.tempId ?? "";
    expect(tempId.startsWith("local-thread-")).toBe(true);

    // The optimistic thread is visible while the daemon starts it, so the box
    // can be typed in; that text must follow the thread to its real id.
    drafts.writeThreadDraft("handoff_host", tempId, "typed while starting");
    expect(await created).toBe(true);

    expect(readThreadDraft("handoff_host", tempId)).toBe("");
    expect(readThreadDraft("handoff_host", realId)).toBe("typed while starting");
  });

  it("keeps a started thread in the opened order under its real id (ADR-114)", async () => {
    const realId = "thread_opened_after_create";
    fake.response.current = {
      type: "thread_created",
      thread_id: realId,
      summary: threadSummary({ threadId: realId, host: "handoff_host" }),
    };

    const created = createThread({
      host: "handoff_host",
      harness: "claude_code",
      workspacePath: "~/code",
      model: "claude-sonnet-4-5",
      prompt: "start this",
    });
    const tempId = getState().pendingCreates[0]?.tempId ?? "";
    expect(openedThreadsForTests()).toContain(tempId);
    expect(await created).toBe(true);

    // The newest thread is the most recently opened, not an unknown log the
    // next trim drops first.
    expect(openedThreadsForTests()).not.toContain(tempId);
    expect(openedThreadsForTests().at(-1)).toBe(realId);
  });

  it("titles an empty prompt's temporary thread with a noun, not the button's verb", async () => {
    fake.response.current = null;
    await setLocalePreference("zh-CN");
    const created = createThread({
      host: "handoff_host",
      harness: "claude_code",
      workspacePath: "~/code",
      model: "claude-sonnet-4-5",
      prompt: "",
    });
    const tempId = getState().pendingCreates.at(-1)?.tempId ?? "";
    expect(getState().threads[tempId]?.title).toBe("新对话");
    await created;
  });

  it("drops the temporary thread's draft when the create fails", async () => {
    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));

    const created = createThread({
      host: "handoff_host",
      harness: "claude_code",
      workspacePath: "~/code",
      model: "claude-sonnet-4-5",
      prompt: "start this",
    });
    const tempId = getState().pendingCreates[0]?.tempId ?? "";
    expect(tempId.startsWith("local-thread-")).toBe(true);

    // The optimistic thread is on screen, so the box can be typed in.
    drafts.writeThreadDraft("handoff_host", tempId, "typed while starting");
    expect(await created).toBe(false);

    // Nothing will ever reconcile this id, and another session could reuse it:
    // its memory-only draft must not outlive the failed create.
    expect(readThreadDraft("handoff_host", tempId)).toBe("");
  });
});

describe("forkThread", () => {
  beforeEach(() => {
    fake.request.mockReset();
    seedHosts([]);
  });

  it("names the source turn and opens the returned fork", async () => {
    const fork = {
      ...threadSummary({ threadId: "thread_fork", host: "fork_host" }),
      forked_from: { thread_id: "thread_source", turn_id: "turn_1" },
    };
    fake.request.mockImplementation(async (raw: unknown) => {
      const request = raw as { type: string };
      if (request.type === "fork_thread") {
        return { type: "thread_forked", thread_id: "thread_fork", summary: fork };
      }
      if (request.type === "get_thread") {
        return { type: "thread", summary: fork, events: [], next_seq: 0, more: false };
      }
      return { type: "ack" };
    });

    expect(await forkThread("thread_source", "turn_1")).toBe(true);

    const request = fake.request.mock.calls[0]?.[0] as
      | { type: string; thread_id: string; turn_id: string }
      | undefined;
    expect(request).toEqual({
      type: "fork_thread",
      thread_id: "thread_source",
      turn_id: "turn_1",
    });
    expect(getState().threads.thread_fork?.forked_from).toEqual({
      thread_id: "thread_source",
      turn_id: "turn_1",
    });
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "thread_fork" });
  });

  /** A fork request the test answers when it chooses. */
  function holdFork(threadId = "thread_fork") {
    const fork = threadSummary({ threadId, host: "fork_host" });
    let release: () => void = () => undefined;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    fake.request.mockImplementation(async (raw: unknown) => {
      const request = raw as { type: string };
      if (request.type === "fork_thread") {
        await held;
        return { type: "thread_forked", thread_id: threadId, summary: fork };
      }
      if (request.type === "get_thread") {
        return { type: "thread", summary: fork, events: [], next_seq: 0, more: false };
      }
      return { type: "ack" };
    });
    return () => release();
  }

  it("leaves the person where they went when the fork arrives late, and offers it", async () => {
    navigate({ kind: "thread", threadId: "thread_source" });
    const release = holdFork();
    const forking = forkThread("thread_source", "turn_1");
    // The person opens another thread while the fork is still being made.
    navigate({ kind: "thread", threadId: "thread_other" });
    release();
    expect(await forking).toBe(true);

    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "thread_other" });
    // The fork is in the list, and a toast opens it.
    expect(getState().threads.thread_fork).toBeDefined();
    const entry = toast.getHistory().at(-1) as {
      title?: unknown;
      action?: { label: string; onClick: () => void };
    };
    expect(entry.title).toBe("Fork ready");
    entry.action?.onClick();
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "thread_fork" });
  });

  it("never opens the fork under words being written, and offers it", async () => {
    navigate({ kind: "thread", threadId: "thread_source" });
    const release = holdFork();
    const forking = forkThread("thread_source", "turn_1");
    fake.typed.count += 1;
    release();
    expect(await forking).toBe(true);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "thread_source" });
    expect(lastToast()?.title).toBe("Fork ready");
  });

  it("makes one fork for a double press", async () => {
    navigate({ kind: "thread", threadId: "thread_source" });
    const release = holdFork();
    const first = forkThread("thread_source", "turn_1");
    const second = forkThread("thread_source", "turn_1");
    release();
    expect(await first).toBe(true);
    expect(await second).toBe(false);
    const forks = fake.request.mock.calls.filter(
      (call) => (call[0] as { type: string }).type === "fork_thread",
    );
    expect(forks).toHaveLength(1);
    // Once it is made, the same turn can be forked again.
    holdFork("thread_fork_2")();
    expect(await forkThread("thread_source", "turn_1")).toBe(true);
  });

  it("names the problem when the turn is still running", async () => {
    fake.request.mockRejectedValueOnce(new Error("This turn is still running."));

    expect(await forkThread("thread_source", "turn_1")).toBe(false);

    const toast = lastToast();
    expect(toast?.variant).toBe("error");
    expect(toast?.title).toBe("Couldn't fork that turn.");
    expect(toast?.description).toContain("still running");
    expect(getState().threads.thread_fork).toBeUndefined();
  });
});

describe("createThread worktrees", () => {
  beforeEach(() => {
    fake.request.mockClear();
    fake.response.current = null;
    seedHosts(["worktree_host"]);
  });

  it("sends the request and keeps the daemon's refusal in the toast", async () => {
    fake.request.mockRejectedValueOnce(
      new Error("the branch `busy` is already checked out at /tmp/busy"),
    );

    const created = await createThread({
      host: "worktree_host",
      harness: "claude_code",
      workspacePath: "/tmp/project",
      model: "claude-sonnet-4-5",
      prompt: "use my branch",
      worktree: "busy",
    });

    expect(created).toBe(false);
    const sent = fake.request.mock.calls[0]?.[0] as { worktree?: unknown } | undefined;
    expect(sent?.worktree).toBe("busy");
    const toast = lastToast();
    expect(toast?.variant).toBe("error");
    expect(toast?.description).toContain("already checked out");
  });
});

describe("new-thread draft starts", () => {
  beforeEach(() => {
    fake.request.mockClear();
    fake.response.current = null;
    seedHosts(["draft_host"]);
  });

  const input = {
    host: "draft_host",
    harness: "claude_code" as const,
    workspacePath: "/tmp/project",
    model: "default",
    prompt: "start here",
    fromDraft: true,
  };

  it("asks the chooser first, and opens a target's draft straight away", () => {
    openNewThread();
    expect(getState().ui.newThreadChooserOpen).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(false);

    openNewThread({ host: "draft_host", chat: true });
    expect(getState().ui.newThreadChooserOpen).toBe(false);
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(getState().ui.newThreadPreset).toEqual({
      host: "draft_host",
      chat: true,
    });

    // Going anywhere else leaves the draft.
    navigate({ kind: "inbox" });
    expect(getState().ui.newThreadOpen).toBe(false);
  });

  it("keeps the draft on screen until the thread exists, then shows it", async () => {
    openNewThread({ host: "draft_host", workspace: "/tmp/project" });
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const started = startThread({ ...input, chat: false });
    expect(getState().ui.newThreadOpen).toBe(true);
    answer({
      type: "thread_created",
      thread_id: "th_draft",
      turn_id: "turn_draft",
      summary: {
        ...threadSummary({ threadId: "th_draft", host: "draft_host" }),
        title: "start here",
      },
    });
    expect(await started).toEqual({ ok: true });
    expect(getState().ui.newThreadOpen).toBe(false);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "th_draft" });
  });

  it("leaves a draft opened for another project open when a slow start lands", async () => {
    openNewThread({ host: "draft_host", workspace: "/tmp/project" });
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const started = startThread({ ...input, chat: false });
    openNewThread({ host: "draft_host", workspace: "/tmp/other" });
    answer({
      type: "thread_created",
      thread_id: "th_slow",
      turn_id: "turn_slow",
      summary: {
        ...threadSummary({ threadId: "th_slow", host: "draft_host" }),
        title: "start here",
      },
    });
    expect(await started).toEqual({ ok: true });
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(getState().ui.newThreadPreset).toEqual({
      host: "draft_host",
      workspace: "/tmp/other",
    });
  });

  it("sends a chat and start-from-origin only when asked", async () => {
    fake.request.mockRejectedValueOnce(new ReinRequestError(protoError("internal", "no")));
    await startThread({ ...input, chat: true, workspacePath: "" });
    expect(fake.request.mock.calls[0]?.[0]).toMatchObject({ chat: true, workspace_path: "" });
    expect(fake.request.mock.calls[0]?.[0]).not.toHaveProperty("start_from_origin");

    fake.request.mockRejectedValueOnce(new ReinRequestError(protoError("internal", "no")));
    await startThread({ ...input, worktree: true, startFromOrigin: true });
    expect(fake.request.mock.calls[1]?.[0]).toMatchObject({
      worktree: true,
      start_from_origin: true,
    });
    expect(fake.request.mock.calls[1]?.[0]).not.toHaveProperty("chat");
  });

  it("starts on a pull request with a request an older daemon refuses", async () => {
    fake.request.mockRejectedValueOnce(new ReinRequestError(protoError("internal", "no")));
    const repo = {
      forge: "github" as const,
      base_url: "https://github.com",
      owner: "acme",
      repo: "widget",
    };
    await startThread({
      ...input,
      worktree: true,
      pull: { repo, number: 7, headSha: "abc1234", title: "Fix the widget" },
    });
    const [request, options] = fake.request.mock.calls[0] ?? [];
    expect(request).toMatchObject({
      type: "start_on_pull_request",
      repo,
      number: 7,
      head_sha: "abc1234",
      thread: { type: "create_thread", prompt: input.prompt, worktree: true },
    });
    expect(options).toMatchObject({ timeoutMs: WORKTREE_START_TIMEOUT_MS });
  });

  it("gives a worktree start the daemon's fetch budget, not the 10 s default", async () => {
    fake.request.mockRejectedValueOnce(new ReinRequestError(protoError("internal", "no")));
    await startThread({ ...input, worktree: true, startFromOrigin: true });
    expect(fake.request.mock.calls[0]?.[1]).toMatchObject({
      timeoutMs: WORKTREE_START_TIMEOUT_MS,
    });
    // Two minutes of ls-remote and two of fetch must fit.
    expect(WORKTREE_START_TIMEOUT_MS).toBeGreaterThan(240_000);
  });

  it("keeps a start whose reply timed out, and finishes it when the daemon announces the thread", async () => {
    openNewThread({ host: "draft_host", workspace: "/tmp/project" });
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        clientProto("internal", "requestTimeout", {
          params: { request: "create_thread", seconds: 300 },
        }),
      ),
    );
    let settled = false;
    const started = startThread({ ...input, worktree: true, startFromOrigin: true }).then(
      (result) => {
        settled = true;
        return result;
      },
    );
    await vi.waitFor(() => expect(lastToast()?.variant).toBe("info"));
    await Promise.resolve();

    // Not a failure: the optimistic row and the draft stay, Start stays busy.
    expect(settled).toBe(false);
    const [pending] = getState().pendingCreates;
    expect(pending).toBeDefined();
    expect(getState().threads[pending?.tempId ?? ""]).toBeDefined();
    expect(getState().ui.newThreadOpen).toBe(true);

    store.setState(
      applyEvent(getState(), {
        seq: 41,
        event: {
          type: "thread_upserted",
          ...threadSummary({ threadId: "th_late", host: "draft_host" }),
          title: "start here",
        },
      }),
    );
    expect(await started).toEqual({ ok: true });
    expect(getState().pendingCreates).toEqual([]);
    expect(getState().threads[pending?.tempId ?? ""]).toBeUndefined();
    expect(getState().ui.newThreadOpen).toBe(false);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "th_late" });
  });

  it("leaves an unreachable remote to the draft instead of a toast", async () => {
    openNewThread({ host: "draft_host", workspace: "/tmp/project" });
    const before = shownToasts().length;
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        protoError("origin_unavailable", "could not reach the remote `origin`: offline"),
      ),
    );
    const result = await startThread({ ...input, worktree: true, startFromOrigin: true });
    expect(result).toMatchObject({ ok: false, error: { code: "origin_unavailable" } });
    expect(shownToasts().length).toBe(before);
    expect(getState().ui.newThreadOpen).toBe(true);
  });

  it("goes to the inbox when a start fails, but not from a thread opened meanwhile", async () => {
    const refused = new ReinRequestError(protoError("origin_unavailable", "offline"));
    openNewThread({ host: "draft_host", workspace: "/tmp/project" });
    fake.request.mockRejectedValueOnce(refused);
    await startThread({ ...input, chat: false });
    expect(getState().ui.route).toEqual({ kind: "inbox" });

    fake.request.mockRejectedValueOnce(refused);
    const started = startThread({ ...input, chat: false });
    navigate({ kind: "thread", threadId: "th_other" });
    await started;
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "th_other" });
  });
});

describe("idempotent starts (ADR-062)", () => {
  const input = {
    host: "start_host",
    harness: "claude_code" as const,
    workspacePath: "/tmp/project",
    model: "default",
    prompt: "one draft",
    worktree: true as const,
    startFromOrigin: true,
  };

  function setConnection(status: "online" | "offline"): void {
    const state = getState();
    store.setState({ ...state, connection: { ...state.connection, status } });
  }

  function created(threadId: string, startId: string) {
    return {
      type: "thread_created",
      thread_id: threadId,
      turn_id: "turn_1",
      summary: {
        ...threadSummary({ threadId, host: "start_host" }),
        title: "one draft",
        start_id: startId,
      },
    };
  }

  beforeEach(() => {
    fake.request.mockReset();
    fake.request.mockImplementation(async () => fake.response.current);
    fake.response.current = null;
    seedHosts(["start_host"]);
    store.setState({ ...getState(), threadLifecycle: 5, pendingCreates: [] });
    setConnection("online");
  });

  afterEach(() => setConnection("offline"));

  it("asks again with the same start id after a timeout and ends with one thread", async () => {
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        clientProto("internal", "requestTimeout", {
          params: { request: "create_thread", seconds: 900 },
        }),
      ),
    );
    fake.request.mockImplementationOnce(async (body: unknown) =>
      created("th_once", (body as { start_id: string }).start_id),
    );

    const result = await startThread({ ...input, startId: "start-timeout" });

    expect(result).toEqual({ ok: true });
    const sent = fake.request.mock.calls.map(([body]) => body as Record<string, unknown>);
    expect(sent).toHaveLength(2);
    expect(sent.map((body) => body.start_id)).toEqual(["start-timeout", "start-timeout"]);
    expect(getState().pendingCreates).toEqual([]);
    expect(Object.keys(getState().threads)).toEqual(["th_once"]);
    expect(lastToast()?.variant).toBe("info");
  });

  it("keeps the start through a dropped connection and asks again after the reconnect", async () => {
    let resent = false;
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw new ReinRequestError(clientProto("internal", "closed"));
    });
    fake.request.mockImplementationOnce(async (body: unknown) => {
      resent = true;
      return created("th_after_drop", (body as { start_id: string }).start_id);
    });

    const started = startThread({ ...input, startId: "start-drop" });
    await vi.waitFor(() => expect(lastToast()?.variant).toBe("info"));

    // Not a failure: the row stays while the connection is down.
    const [pending] = getState().pendingCreates;
    expect(pending?.startId).toBe("start-drop");
    expect(getState().threads[pending?.tempId ?? ""]).toBeDefined();
    expect(resent).toBe(false);

    setConnection("online");
    expect(await started).toEqual({ ok: true });
    expect(resent).toBe(true);
    const sent = fake.request.mock.calls.map(([body]) => body as Record<string, unknown>);
    expect(sent.map((body) => body.start_id)).toEqual(["start-drop", "start-drop"]);
    expect(Object.keys(getState().threads)).toEqual(["th_after_drop"]);
    expect(getState().pendingCreates).toEqual([]);
  });

  describe("once a run of the daemon that may have lost the id answers (ADR-321)", () => {
    const loseAnswer = () => {
      fake.request.mockImplementationOnce(async () => {
        setConnection("offline");
        throw new ReinRequestError(clientProto("internal", "closed"));
      });
    };
    const creates = () =>
      fake.request.mock.calls.filter(
        ([body]) => (body as { type: string }).type === "create_thread",
      );

    beforeEach(() => {
      fake.client.history = "run_1";
      fake.client.goesOn = [];
      store.setState({ ...getState(), savedData: null, lastSyncAt: 1, loadingThreads: false });
    });

    it("asks it again under the same id where it goes on from the one before", async () => {
      loseAnswer();
      const started = startThread({ ...input, startId: "start-restart" });
      await vi.waitFor(() => expect(creates()).toHaveLength(1));
      fake.client.history = "run_2";
      fake.client.goesOn = ["run_1"];
      fake.request.mockImplementationOnce(async () => created("th_restart", "start-restart"));
      setConnection("online");
      expect(await started).toEqual({ ok: true });
      const ids = creates().map(([body]) => (body as { start_id: string }).start_id);
      expect(ids).toEqual(["start-restart", "start-restart"]);
    });

    it("does not ask again, and says that nobody knows", async () => {
      loseAnswer();
      const started = startThread({ ...input, startId: "start-forgotten" });
      await vi.waitFor(() => expect(creates()).toHaveLength(1));
      fake.client.history = "run_2";
      setConnection("online");
      expect(await started).toMatchObject({ ok: false });
      expect(creates()).toHaveLength(1);
      expect(getState().pendingCreates).toEqual([]);
      expect(lastToast()?.title).toBe("The thread may have started on start_host.");
      expect(lastToast()?.description).not.toContain("Nothing is running");
    });

    it("finds its thread in the list, as after most restarts", async () => {
      loseAnswer();
      const started = startThread({ ...input, startId: "start-listed" });
      await vi.waitFor(() => expect(creates()).toHaveLength(1));
      fake.client.history = "run_2";
      const { summary } = created("th_listed", "start-listed");
      store.setState({ ...getState(), threads: { ...getState().threads, th_listed: summary } });
      setConnection("online");
      expect(await started).toEqual({ ok: true });
      expect(creates()).toHaveLength(1);
      expect(getState().pendingCreates).toEqual([]);
      expect(getState().threads.th_listed).toBeDefined();
    });

    it.each([
      ["the run that got it", "run_1", 1],
      ["another run", "run_2", 0],
    ])(
      "settles a saved one only once the first hello says that %s is there",
      async (_, run, copies) => {
        setConnection("offline");
        fake.client.history = "";
        fake.request.mockImplementation(async () => created("th_early", "start-early"));
        const started = startThread({ ...input, startId: "start-early", sentTo: "run_1" });
        // However long that takes, nothing is given up.
        await new Promise((resolve) => setTimeout(resolve, 50));
        expect(creates()).toEqual([]);
        expect(getState().pendingCreates).toMatchObject([{ startId: "start-early" }]);
        fake.client.history = run;
        setConnection("online");
        expect(await started).toMatchObject({ ok: copies === 1 });
        expect(creates()).toHaveLength(copies);
      },
    );

    it("looks for as long as the list takes to come", async () => {
      clearToasts();
      vi.useFakeTimers();
      try {
        const { summary } = created("th_slow_list", "start-slow-list");
        store.setState({ ...getState(), lastSyncAt: null, loadingThreads: true });
        const started = startThread({ ...input, startId: "start-slow-list", sentTo: "run_0" });
        await vi.advanceTimersByTimeAsync(10_500);
        expect(toastsOnScreen()).toEqual(["Still starting on start_host."]);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(getState().pendingCreates).toMatchObject([{ startId: "start-slow-list" }]);
        // The connection goes once more before the list is there.
        setConnection("offline");
        await vi.advanceTimersByTimeAsync(60_000);
        setConnection("online");
        store.setState({
          ...getState(),
          lastSyncAt: 2,
          loadingThreads: false,
          threads: { ...getState().threads, th_slow_list: summary },
        });
        await vi.advanceTimersByTimeAsync(1_000);
        expect(await started).toEqual({ ok: true });
        expect(getState().pendingCreates).toEqual([]);
        expect(creates()).toEqual([]);
      } finally {
        vi.useRealTimers();
      }
    });

    it("only looks for one that an older build saved, which names no run", async () => {
      const saved = { ...input, startId: "start-older-build", sentTo: "" };
      const { summary } = created("th_older_build", "start-older-build");
      store.setState({ ...getState(), threads: { th_older_build: summary } });
      expect(await startThread(saved)).toEqual({ ok: true });
      store.setState({ ...getState(), threads: {} });
      expect(await startThread(saved)).toMatchObject({ ok: false });
      expect(creates()).toEqual([]);
    });

    it("sends one that was saved with its draft only to the run that got it", async () => {
      const saved = { ...input, startId: "start-saved" };
      expect(await startThread({ ...saved, sentTo: "run_0" })).toMatchObject({ ok: false });
      expect(creates()).toEqual([]);
      expect(lastToast()?.title).toBe("The thread may have started on start_host.");

      fake.request.mockImplementationOnce(async () => created("th_saved", "start-saved"));
      expect(await startThread({ ...saved, sentTo: "run_1" })).toEqual({ ok: true });
      expect(creates()).toHaveLength(1);
    });
  });

  it("ends the start with the daemon's real refusal when it is asked again", async () => {
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        clientProto("internal", "requestTimeout", {
          params: { request: "create_thread", seconds: 900 },
        }),
      ),
    );
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(protoError("invalid_request", "the branch is checked out elsewhere")),
    );

    const result = await startThread({ ...input, startId: "start-refused" });

    expect(result).toMatchObject({ ok: false, error: { code: "invalid_request" } });
    expect(getState().pendingCreates).toEqual([]);
    expect(Object.keys(getState().threads)).toEqual([]);
    expect(lastToast()?.variant).toBe("error");
  });

  it("keeps the history of a thread already in the list when a resend answers with it", async () => {
    // A reload or reconnect listed the thread, and its transcript is loaded.
    const history = { ...createThreadLog(), loaded: true, nextSeq: 42 };
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        th_listed: threadSummary({ threadId: "th_listed", host: "start_host" }),
      },
      logs: { ...state.logs, th_listed: history },
    });
    fake.request.mockImplementationOnce(async () => created("th_listed", "start-listed"));

    expect(await startThread({ ...input, startId: "start-listed" })).toEqual({ ok: true });

    expect(getState().logs.th_listed).toEqual(history);
    expect(getState().pendingCreates).toEqual([]);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "th_listed" });
  });

  it("loads the history of a listed thread a resend answers with, when it has none yet", async () => {
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        th_unread: threadSummary({ threadId: "th_unread", host: "start_host" }),
      },
    });
    fake.request.mockImplementationOnce(async () => created("th_unread", "start-unread"));
    fake.request.mockImplementationOnce(async () => ({
      type: "thread",
      events: [],
      next_seq: 9,
      more: false,
    }));

    expect(await startThread({ ...input, startId: "start-unread" })).toEqual({ ok: true });

    expect(fake.request.mock.calls[1]?.[0]).toEqual({
      type: "get_thread",
      thread_id: "th_unread",
      since_seq: 0,
      skip_summaries: true,
    });
    await vi.waitFor(() => expect(getState().logs.th_unread?.loaded).toBe(true));
    expect(getState().logs.th_unread?.nextSeq).toBe(9);
  });

  it("joins a start that is already running instead of sending it twice", async () => {
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const first = startThread({ ...input, startId: "start-join" });
    const second = startThread({ ...input, startId: "start-join" });
    expect(second).toBe(first);
    expect(getState().pendingCreates).toHaveLength(1);
    answer(created("th_join", "start-join"));
    expect(await first).toEqual({ ok: true });
    expect(fake.request).toHaveBeenCalledTimes(1);
  });

  it("never lets another device's new thread take this client's pending start", async () => {
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const started = startThread({ ...input, startId: "start-mine" });
    const [pending] = getState().pendingCreates;

    // Same words, another start id: someone else's thread.
    store.setState(
      applyEvent(getState(), {
        seq: 70,
        event: {
          type: "thread_upserted",
          ...threadSummary({ threadId: "th_theirs", host: "start_host" }),
          title: "one draft",
          start_id: "start-theirs",
        },
      }),
    );
    // No start id at all (an older client), and nothing in common.
    store.setState(
      applyEvent(getState(), {
        seq: 71,
        event: {
          type: "thread_upserted",
          ...threadSummary({ threadId: "th_old_client", host: "start_host" }),
          title: "unrelated",
        },
      }),
    );
    expect(getState().pendingCreates).toEqual([pending]);
    expect(getState().threads[pending?.tempId ?? ""]).toBeDefined();

    // Ours, matched by its id.
    store.setState(
      applyEvent(getState(), {
        seq: 72,
        event: {
          type: "thread_upserted",
          ...threadSummary({ threadId: "th_mine", host: "start_host" }),
          title: "a generated title",
          start_id: "start-mine",
        },
      }),
    );
    expect(getState().pendingCreates).toEqual([]);
    expect(getState().threads[pending?.tempId ?? ""]).toBeUndefined();
    answer(created("th_mine", "start-mine"));
    expect(await started).toEqual({ ok: true });
  });
});

describe("manual placements", () => {
  it("notes a placement after the daemon accepts the move", async () => {
    fake.response.current = { type: "ack" };
    const seen: string[] = [];
    const unsubscribe = onManualPlacement((threadId) => seen.push(threadId));

    await unsettleThread("thread_placed");
    unsubscribe();

    expect(seen).toEqual([fixedThreadId("thread_placed")]);
  });

  it("leaves no placement note when the move fails", async () => {
    fake.response.current = null;
    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));
    const seen: string[] = [];
    const unsubscribe = onManualPlacement((threadId) => seen.push(threadId));

    await unsettleThread("thread_failed");
    unsubscribe();

    expect(seen).toEqual([]);
  });
});

describe("stored lifecycle (ADR-056)", () => {
  const sent = () => fake.request.mock.calls.map((call) => call[0] as { type: string });

  function seed(threadId: string, patch: Partial<ThreadSummary> = {}, lifecycle = 2) {
    const state = getState();
    store.setState({
      ...state,
      threadLifecycle: lifecycle,
      threads: {
        ...state.threads,
        [threadId]: { ...threadSummary({ threadId, host: "atlas" }), ...patch },
      },
    });
  }

  beforeEach(() => {
    fake.response.current = { type: "ack" };
    fake.request.mockClear();
    resetThreadUndo();
    // Sonner dismisses the replaced Undo toast on the next frame.
    vi.stubGlobal("requestAnimationFrame", (callback: () => void) => setTimeout(callback, 0));
    vi.stubGlobal("cancelAnimationFrame", (handle: ReturnType<typeof setTimeout>) =>
      clearTimeout(handle),
    );
  });

  afterEach(() => {
    store.setState({ ...getState(), threadLifecycle: 1 });
    resetThreadUndo();
    setConfirmUnpin(false);
    vi.unstubAllGlobals();
  });

  it("uses the legacy requests on a daemon older than ADR-056", async () => {
    seed("thread_old", {}, 1);
    await settleThread("thread_old");
    await unsettleThread("thread_old");
    await pinThread("thread_old");
    await unpinThread("thread_old");
    await snoozeThread("thread_old", "2999-01-01T00:00:00.000Z");
    expect(await setThreadAutoSettle("thread_old", false)).toBe(false);
    openThread("thread_old");
    expect(sent()).toEqual([
      { type: "set_thread_tab", thread_id: "thread_old", tab: "settled", pinned: false },
      { type: "set_thread_tab", thread_id: "thread_old", tab: "done", pinned: false },
      { type: "set_thread_tab", thread_id: "thread_old", tab: "working", pinned: true },
      { type: "set_thread_tab", thread_id: "thread_old", tab: "working", pinned: false },
      { type: "snooze", thread_id: "thread_old", until: "2999-01-01T00:00:00.000Z" },
    ]);
  });

  it("sends the stored commands and visits on open", async () => {
    seed("thread_new");
    await settleThread("thread_new");
    await unsettleThread("thread_new");
    await pinThread("thread_new");
    await unpinThread("thread_new");
    await setThreadAutoSettle("thread_new", false);
    openThread("thread_new");
    expect(sent()).toEqual([
      { type: "settle_thread", thread_id: "thread_new" },
      { type: "unsettle_thread", thread_id: "thread_new", restore: false },
      // A new pin goes to the top of the pinned run.
      { type: "pin_thread", thread_id: "thread_new", order_key: "n" },
      { type: "unpin_thread", thread_id: "thread_new" },
      { type: "set_thread_auto_settle", thread_id: "thread_new", enabled: false },
      { type: "visit_thread", thread_id: "thread_new" },
    ]);
  });

  it("puts a new pin above the pins that already have a key", async () => {
    seed("thread_pinned", {
      pinned: true,
      pinned_at: "2026-01-01T00:00:00.000Z",
      pin_order_key: "c",
    });
    seed("thread_pin_me");
    await pinThread("thread_pin_me");
    const pin = sent()[0] as { order_key?: string };
    expect(pin.order_key && pin.order_key < "c").toBe(true);
  });

  it("undoes a settle by putting the thread back where it was", async () => {
    seed("thread_back", {
      pinned: true,
      pinned_at: "2026-01-01T00:00:00.000Z",
      pin_order_key: "c",
      unsettled_at: "2026-01-01T01:00:00.000Z",
      snooze_until: "2999-01-01T00:00:00.000Z",
    });
    await settleThread("thread_back");
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(3));
    expect(sent()).toEqual([
      {
        type: "unsettle_thread",
        thread_id: "thread_back",
        restore: true,
        restore_unsettled_at: "2026-01-01T01:00:00.000Z",
      },
      { type: "pin_thread", thread_id: "thread_back", order_key: "c" },
      { type: "snooze", thread_id: "thread_back", until: "2999-01-01T00:00:00.000Z" },
    ]);
  });

  it("undoes a second snooze by restoring the first one", async () => {
    const monday = "2999-01-04T09:00:00.000Z";
    seed("thread_resnoozed", { snooze_until: monday, snoozed_until: monday });
    await snoozeThread("thread_resnoozed", "2999-01-01T01:00:00.000Z");
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()).toEqual([{ type: "snooze", thread_id: "thread_resnoozed", until: monday }]);
  });

  it("undoes a bulk snooze with each thread's own earlier snooze", async () => {
    const monday = "2999-01-04T09:00:00.000Z";
    seed("thread_bulk_a", { snooze_until: monday, snoozed_until: monday });
    seed("thread_bulk_b");
    await runBulkThreadAction("snooze", ["thread_bulk_a", "thread_bulk_b"], {
      until: "2999-01-01T01:00:00.000Z",
    });
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(2));
    expect(sent()).toEqual(
      expect.arrayContaining([
        { type: "snooze", thread_id: "thread_bulk_a", until: monday },
        { type: "snooze", thread_id: "thread_bulk_b", until: null },
      ]),
    );
  });

  it("settles a range with one Undo that restores every row", async () => {
    const ids = ["thread_range_a", "thread_range_b", "thread_range_c"];
    seed("thread_range_a", {
      pinned: true,
      pinned_at: "2026-01-01T00:00:00.000Z",
      pin_order_key: "c",
    });
    seed("thread_range_b", { active_order_key: "m" });
    seed("thread_range_c");
    const before = shownToasts().length;
    await settleThreads(ids);
    expect(sent()).toEqual(ids.map((thread_id) => ({ type: "settle_thread", thread_id })));
    const raised = shownToasts().slice(before);
    expect(raised.map((toast) => toast.title)).toEqual(["Settled 3 threads"]);
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(5));
    expect(sent()).toEqual(
      expect.arrayContaining([
        { type: "pin_thread", thread_id: "thread_range_a", order_key: "c" },
        { type: "reorder_active_thread", thread_id: "thread_range_b", order_key: "m" },
        { type: "unsettle_thread", thread_id: "thread_range_c", restore: true },
      ]),
    );
    expect(undoLatestThreadAction()).toBe(false);
  });

  it.each([
    { name: "a Working thread", patch: { tab: "working" as const }, tab: "working", pinned: false },
    { name: "a Done thread", patch: { tab: "done" as const }, tab: "done", pinned: false },
    {
      name: "a pinned Working thread",
      patch: { tab: "working" as const, pinned: true },
      tab: "working",
      pinned: true,
    },
  ])("undoes a settle on an older daemon by moving $name back", async ({ patch, tab, pinned }) => {
    seed("thread_legacy_back", patch, 1);
    await settleThread("thread_legacy_back");
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()).toEqual([
      { type: "set_thread_tab", thread_id: "thread_legacy_back", tab, pinned },
    ]);
  });

  it("withdraws a pending Undo when the connection is ready again", async () => {
    seed("thread_reconnect", { tab: "done" });
    await settleThread("thread_reconnect");
    startConnection();
    expect(fake.ready.current).not.toBeNull();
    fake.response.current = { type: "threads", threads: [] };
    fake.ready.current?.({
      reconnected: true,
      hosts: [],
      localHostId: "atlas",
      daemonTimezone: "",
      threadLifecycle: 2,
      serverVersion: "test",
      selfUpdate: null,
      deviceId: "device_test",
      daemonMachineId: null,
    });
    fake.request.mockClear();
    // The Undo was planned from the list before the reconnect; it must not fire.
    expect(undoLatestThreadAction()).toBe(false);
    await new Promise((resolve) => setTimeout(resolve, 0));
    // A reconnect reloads the list and open logs, and restores nothing.
    expect(
      sent().filter((request) => !["list_threads", "get_thread"].includes(request.type)),
    ).toEqual([]);
  });

  it("restores an archived thread from the settle toggle, never un-settling it", async () => {
    seed("thread_away", { settled_override: "settled", section: "settled" }, 6);
    toggleSettle("thread_away");
    seed(
      "thread_away",
      { settled_override: "settled", section: "settled", archived_at: "2026-01-01T00:00:00.000Z" },
      6,
    );
    toggleSettle("thread_away");
    await vi.waitFor(() => expect(sent()).toHaveLength(2));
    expect(sent()).toEqual([
      { type: "unsettle_thread", thread_id: "thread_away", restore: false },
      { type: "unarchive_thread", thread_id: "thread_away" },
    ]);
  });

  it("undoes an archive by restoring the thread, in the one Undo notice", async () => {
    seed("thread_arch_a", {}, 6);
    seed("thread_arch_b", {}, 6);
    await archiveThread("thread_arch_a");
    expect(lastToast()?.title).toBe("Archived 1 thread");
    expect(lastToast()?.description).toBe("Find it in Settings → Threads.");
    await archiveThread("thread_arch_b");
    expect(lastToast()?.title).toBe("Archived 2 threads");
    fake.request.mockClear();
    expect(undoLatestThreadAction()).toBe(true);
    await vi.waitFor(() => expect(sent()).toHaveLength(2));
    expect(sent()).toEqual(
      expect.arrayContaining([
        { type: "unarchive_thread", thread_id: "thread_arch_a" },
        { type: "unarchive_thread", thread_id: "thread_arch_b" },
      ]),
    );
  });

  it("archiving takes down an older Undo, and a later placement takes down the archive's", async () => {
    seed("thread_arch", {}, 6);
    await snoozeThread("thread_arch", "2999-01-01T00:00:00.000Z");
    await archiveThread("thread_arch");
    expect(currentUndoNotice()).toEqual({ action: "archived", count: 1 });
    for (const act of [unarchiveThread, unsettleThread, pinThread]) {
      await archiveThread("thread_arch");
      expect(currentUndoNotice()).toEqual({ action: "archived", count: 1 });
      await act("thread_arch");
      expect(currentUndoNotice()).toBeNull();
    }
    await archiveThread("thread_arch");
    await settleThread("thread_arch");
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 1 });
  });

  it("offers no Undo for an archive the daemon refused", async () => {
    seed("thread_arch_refused", {}, 6);
    fake.request.mockRejectedValueOnce(new Error("a turn is running"));
    expect(await archiveThread("thread_arch_refused")).toBe(false);
    expect(currentUndoNotice()).toBeNull();
  });

  it("offers no Undo for an action the daemon refused", async () => {
    seed("thread_refused");
    fake.request.mockRejectedValueOnce(new Error("a turn is running"));
    await settleThread("thread_refused");
    expect(undoLatestThreadAction()).toBe(false);
  });

  it("asks before unpinning when this device wants a confirmation", async () => {
    seed("thread_confirm", { pinned: true, pinned_at: "2026-01-01T00:00:00.000Z" });
    setConfirmUnpin(true);
    requestUnpin("thread_confirm");
    expect(getState().ui.unpinConfirm).toBe("thread_confirm");
    expect(sent()).toEqual([]);
    togglePin("thread_confirm");
    expect(sent()).toEqual([]);
    store.setState({ ...getState(), ui: { ...getState().ui, unpinConfirm: null } });
  });

  it("notes a stored settle as the person's placement", async () => {
    seed("thread_placed_v2");
    const seen: string[] = [];
    const unsubscribe = onManualPlacement((threadId) => seen.push(threadId));
    await settleThread("thread_placed_v2");
    unsubscribe();
    expect(seen).toEqual([fixedThreadId("thread_placed_v2")]);
  });

  it("ignores a refused visit", async () => {
    store.setState({ ...getState(), threadLifecycle: 2 });
    fake.request.mockRejectedValueOnce(new Error("view-only device"));
    const before = shownToasts().length;
    expect(() => openThread("thread_view_only")).not.toThrow();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(shownToasts().length).toBe(before);
  });
});

describe("thread action failures", () => {
  afterEach(() => setLocalePreference("system"));

  it("say which action failed on which host, in the active language", async () => {
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        thread_tab: threadSummary({ threadId: "thread_tab", host: "atlas" }),
      },
    });
    fake.response.current = null;

    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));
    await unsettleThread("thread_tab");
    expect(lastToast()?.title).toBe("Un-settling failed on atlas.");

    await setLocalePreference("es");
    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));
    const pending = settleThread("thread_tab");
    // What is in flight is a kind; nothing stores English words.
    expect(getState().pendingActions.thread_tab).toBe("settle");
    await pending;
    const toast = lastToast();
    expect(toast?.title).toBe("No se pudo resolver el hilo en atlas.");
    expect(toast?.description).toBe(
      "Vuelve a intentarlo. Si sigue ocurriendo, abre los detalles de la conexión en la barra de estado.",
    );
    expect(getState().pendingActions.thread_tab).toBeUndefined();
  });

  it("name the thread in Spanish, so settling does not read as solving", async () => {
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        thread_settle: threadSummary({ threadId: "thread_settle", host: "atlas" }),
      },
    });
    fake.response.current = null;
    await setLocalePreference("es");

    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));
    await settleThread("thread_settle");
    expect(lastToast()?.title).toBe("No se pudo resolver el hilo en atlas.");

    fake.request.mockRejectedValueOnce(new Error("the host is unreachable"));
    await pinThread("thread_settle");
    expect(lastToast()?.title).toBe("No se pudo fijar el hilo en atlas.");
  });
});

describe("actions cut off by a dropped connection (ADR-210)", () => {
  const dropped = () => new ReinRequestError(clientProto("internal", "closed"));
  const sentBodies = () => fake.request.mock.calls.map((call) => call[0] as { type: string });

  function seedThread(threadId: string, patch: Partial<ThreadSummary> = {}) {
    const state = getState();
    const log = createThreadLog();
    log.loaded = true;
    log.approvals = { ap_1: { status: "pending" } };
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        [threadId]: { ...threadSummary({ threadId, host: "atlas" }), ...patch },
      },
      logs: { ...state.logs, [threadId]: log },
    });
  }

  const approvalStatus = (threadId: string) => getState().logs[threadId]?.approvals.ap_1?.status;

  beforeEach(() => {
    fake.response.current = { type: "ack" };
    fake.request.mockClear();
  });

  it("say a thread action may not have been sent, not that it failed", async () => {
    seedThread("thread_cut");
    fake.request.mockRejectedValueOnce(dropped());
    await pinThread("thread_cut");
    expect(lastToast()).toMatchObject({
      title: "This may not have reached atlas.",
      variant: "info",
    });
    expect(getState().pendingActions.thread_cut).toBeUndefined();
  });

  it("still report a thread action that never left this device as failed", async () => {
    seedThread("thread_unsent");
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(clientProto("internal", "notConnected")),
    );
    await pinThread("thread_unsent");
    expect(lastToast()).toMatchObject({ title: "Pinning failed on atlas.", variant: "error" });
  });

  it("mark an approval answer cut off by a drop as unclear, with no failure toast", async () => {
    seedThread("thread_answer");
    const toastsBefore = shownToasts().length;
    fake.request.mockRejectedValueOnce(dropped());
    await respondApproval("thread_answer", "ap_1", "approve");
    expect(approvalStatus("thread_answer")).toBe("unclear");
    expect(shownToasts()).toHaveLength(toastsBefore);
  });

  it("mark an answer the daemon could not confirm as unclear, with no failure toast", async () => {
    seedThread("thread_unconfirmed");
    const toastsBefore = shownToasts().length;
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        protoError(
          "delivery_unclear",
          "the answer to approval ap_1 may not have reached the agent: timed out",
        ),
        null,
      ),
    );
    await respondApproval("thread_unconfirmed", "ap_1", "approve");
    expect(approvalStatus("thread_unconfirmed")).toBe("unclear");
    expect(shownToasts()).toHaveLength(toastsBefore);
  });

  it("leave a card settled when the replay resolved it before the drop was reported", async () => {
    seedThread("thread_replayed");
    fake.request.mockImplementationOnce(async () => {
      // The answer arrived: the daemon's `approval_resolved` came back on the
      // new socket before this request gave up.
      store.setState(
        applyEvent(getState(), {
          seq: 1,
          event: {
            type: "approval_resolved",
            thread_id: "thread_replayed",
            approval_id: "ap_1",
            option_id: null,
            by_device: null,
          },
        } as EventEnvelope),
      );
      throw dropped();
    });
    await respondApproval("thread_replayed", "ap_1", "approve");
    expect(approvalStatus("thread_replayed")).toBe("resolved");
  });

  it("send a Stop that names no turn only while the computer is connected (ADR-297)", async () => {
    const link = (status: "online" | "degraded") => {
      const state = getState();
      store.setState({ ...state, connection: { ...state.connection, status } });
    };
    const before = getState().connection;
    try {
      // It only ends a wait: after a reconnect it would stop whatever runs then.
      seedThread("thread_waits");
      link("degraded");
      await interruptThread("thread_waits");
      expect(sentBodies()).toEqual([]);
      expect(getState().pendingActions.thread_waits).toBeUndefined();
      link("online");
      await interruptThread("thread_waits");
      expect(sentBodies()).toEqual([{ type: "interrupt", thread_id: "thread_waits" }]);

      // One that names its turn is safe to hold.
      fake.request.mockClear();
      seedThread("thread_runs", { active_turn_id: "turn_seen" });
      link("degraded");
      await interruptThread("thread_runs");
      expect(sentBodies()).toHaveLength(1);
    } finally {
      store.setState({ ...getState(), connection: before });
    }
  });

  it("name the turn a Stop is for", async () => {
    seedThread("thread_stop", { active_turn_id: "turn_seen" });
    await interruptThread("thread_stop");
    expect(sentBodies()).toEqual([
      { type: "interrupt", thread_id: "thread_stop", turn_id: "turn_seen" },
    ]);
  });

  /** A page of `get_thread` for `threadId` with `events`. */
  const page = (threadId: string, events: unknown[]) => ({
    type: "thread",
    summary: threadSummary({ threadId, host: "atlas" }),
    events,
    next_seq: events.length,
    more: false,
  });
  const requested = (threadId: string, seq: number) => ({
    seq,
    event: {
      type: "approval_requested",
      thread_id: threadId,
      turn_id: "turn_1",
      approval_id: "ap_1",
      kind: "command",
      prompt: "run the tests?",
      options: [],
    },
  });
  const resolved = (threadId: string, seq: number) => ({
    seq,
    event: {
      type: "approval_resolved",
      thread_id: threadId,
      approval_id: "ap_1",
      option_id: null,
      by_device: null,
    },
  });

  it("keep an answer that became unclear while a catch-up ran, not the sending state it began with", async () => {
    seedThread("thread_catchup");
    let dropAnswer: (error: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          dropAnswer = reject;
        }),
    );
    const answering = respondApproval("thread_catchup", "ap_1", "approve");
    expect(approvalStatus("thread_catchup")).toBe("sending");
    // A catch-up starts from the log as it is now: the card is `sending`.
    let finishPage: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishPage = resolve;
        }),
    );
    const loading = loadThread("thread_catchup", 0);
    // The answer's reply is lost: the card says so.
    dropAnswer(dropped());
    await answering;
    expect(approvalStatus("thread_catchup")).toBe("unclear");
    // The catch-up's empty replay must not put it back on `sending`.
    finishPage(page("thread_catchup", []));
    await loading;
    expect(approvalStatus("thread_catchup")).toBe("unclear");
  });

  it("keep an unclear card on a fresh reload while it is pending, and settle it when the replay resolved it", async () => {
    seedThread("thread_fresh");
    fake.request.mockRejectedValueOnce(dropped());
    await respondApproval("thread_fresh", "ap_1", "approve");
    expect(approvalStatus("thread_fresh")).toBe("unclear");

    fake.request.mockResolvedValueOnce(page("thread_fresh", [requested("thread_fresh", 1)]));
    await loadThread("thread_fresh", 0, { fresh: true });
    expect(approvalStatus("thread_fresh")).toBe("unclear");

    fake.request.mockResolvedValueOnce(
      page("thread_fresh", [requested("thread_fresh", 1), resolved("thread_fresh", 2)]),
    );
    await loadThread("thread_fresh", 0, { fresh: true });
    expect(approvalStatus("thread_fresh")).toBe("resolved");
  });

  it("say nothing when a refused resend finds its card already resolved by the replay", async () => {
    seedThread("thread_replay_first");
    const toastsBefore = shownToasts().length;
    fake.request.mockImplementationOnce(async () => {
      store.setState(applyEvent(getState(), resolved("thread_replay_first", 1) as EventEnvelope));
      throw new ReinRequestError(protoError("not_found", "approval ap_1 is not pending"));
    });
    await respondApproval("thread_replay_first", "ap_1", "approve");
    expect(approvalStatus("thread_replay_first")).toBe("resolved");
    expect(shownToasts()).toHaveLength(toastsBefore);
  });

  it("never call a card the daemon no longer has still pending, and settle it when the replay comes after", async () => {
    seedThread("thread_refused_first");
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(protoError("not_found", "approval ap_1 is not pending")),
    );
    await respondApproval("thread_refused_first", "ap_1", "approve");
    const toast = lastToast();
    expect(toast).toMatchObject({ title: "Couldn't send Go to atlas.", variant: "error" });
    expect(toast?.description).toContain("no longer waiting for an answer");
    expect(toast?.description).not.toContain("still pending");
    expect(approvalStatus("thread_refused_first")).toBe("error");
    store.setState(applyEvent(getState(), resolved("thread_refused_first", 1) as EventEnvelope));
    expect(approvalStatus("thread_refused_first")).toBe("resolved");
  });

  it("report a bulk action cut off by a drop as a note, never as threads that did not change", async () => {
    for (const id of ["bulk_a", "bulk_b"]) seedThread(id);
    fake.request.mockImplementation(async (body: unknown) => {
      if ((body as { thread_id?: string }).thread_id === "bulk_b") throw dropped();
      return { type: "ack" };
    });
    try {
      const toastsBefore = shownToasts().length;
      const done = await runBulkThreadAction("pin", ["bulk_a", "bulk_b"]);
      expect([...done]).toEqual(["bulk_a"]);
      const shown = shownToasts().slice(toastsBefore);
      expect(shown.filter((toast) => toast.variant === "error")).toEqual([]);
      expect(shown.some((toast) => toast.title.includes("pinned"))).toBe(false);
      expect(shown.at(-1)).toMatchObject({
        variant: "info",
        title: "1 thread may not have changed",
      });
      expect(shown.at(-1)?.description).toContain(
        "The request for 1 thread may not have reached the host.",
      );
    } finally {
      fake.request.mockImplementation(async () => fake.response.current);
    }
  });

  it("report a mixed bulk batch's refusals as failed and its unknown outcomes apart", async () => {
    for (const id of ["mix_a", "mix_b", "mix_c", "mix_d"]) seedThread(id);
    fake.request.mockImplementation(async (body: unknown) => {
      const id = (body as { thread_id?: string }).thread_id;
      if (id === "mix_b" || id === "mix_d") throw dropped();
      if (id === "mix_c") {
        throw new ReinRequestError(protoError("conflict", "it is moving to another computer"));
      }
      return { type: "ack" };
    });
    try {
      const toastsBefore = shownToasts().length;
      await runBulkThreadAction("pin", ["mix_a", "mix_b", "mix_c", "mix_d"]);
      const shown = shownToasts().slice(toastsBefore);
      const failed = shown.find((toast) => toast.variant === "error");
      const unclear = shown.find((toast) => toast.variant === "info");
      // One refused: only that one is counted as unchanged.
      expect(failed?.title).toBe("1 of 4 threads pinned");
      expect(failed?.description).toContain("1 thread on the host did not change.");
      expect(failed?.description).toContain("it is moving to another computer");
      expect(failed?.description).not.toContain("may not have reached");
      expect(unclear?.title).toBe("2 threads may not have changed");
      expect(unclear?.description).toContain(
        "The request for 2 threads may not have reached the host.",
      );
    } finally {
      fake.request.mockImplementation(async () => fake.response.current);
    }
  });
});

describe("planRewind", () => {
  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockClear();
  });

  it("asks the daemon what the selected prompt's rewind would do", async () => {
    fake.response.current = {
      type: "rewind_plan",
      plan: { method: "handoff", files_enabled: false, files_available: false, left_alone: [] },
    };
    const plan = await planRewind("th_plan", "item_user_1");
    expect(fake.request).toHaveBeenCalledWith({
      type: "rewind_plan",
      thread_id: "th_plan",
      before_item_id: "item_user_1",
    });
    expect(plan.method).toBe("handoff");
    expect(plan.files_enabled).toBe(false);
  });
});

describe("rewindThread", () => {
  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockClear();
    seedHosts([]);
  });
  afterEach(() => setLocalePreference("en"));

  it("reports the method the daemon really used", async () => {
    fake.response.current = {
      type: "rewound",
      prompt: {
        thread_id: "th_rewind",
        before_item_id: "item_user_1",
        prompt: "try again",
        attachments: [],
        files_restored: false,
        left_alone: [],
        method: "handoff",
      },
    };
    const prompt = await rewindThread("th_rewind", "item_user_1", false);
    expect(prompt?.method).toBe("handoff");
    expect(lastToast()?.description).toContain("fresh session");
  });

  it("words a generic agent's native rewind without a name slot", async () => {
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        th_rewind_acp: {
          ...threadSummary({ threadId: "th_rewind_acp", host: "atlas" }),
          harness: "acp",
        },
      },
    });
    fake.response.current = {
      type: "rewound",
      prompt: {
        thread_id: "th_rewind_acp",
        before_item_id: "item_user_1",
        prompt: "try again",
        attachments: [],
        files_restored: false,
        left_alone: [],
        method: "native",
      },
    };
    await setLocalePreference("zh-CN");
    await rewindThread("th_rewind_acp", "item_user_1", false);
    expect(lastToast()?.description).toBe("该智能体已从自己的历史中删除被移除的回合。");
  });

  it("lists the files it left alone the way the dialog did", async () => {
    fake.response.current = {
      type: "rewound",
      prompt: {
        thread_id: "th_rewind",
        before_item_id: "item_user_1",
        prompt: "try again",
        attachments: [],
        files_restored: true,
        left_alone: [".env", "a.log", "b.log", "c.log", "d.log"],
        method: "handoff",
      },
    };
    await rewindThread("th_rewind", "item_user_1", true);
    expect(lastToast()?.description).toContain(
      "Ignored files left as they are: .env, a.log, b.log, c.log, and 1 more.",
    );
  });
});

describe("rewind fallback notice", () => {
  const envelope = (replayed: boolean): EventEnvelope => ({
    seq: 1,
    replayed,
    event: {
      type: "rewind_fell_back",
      thread_id: "th_fallback",
      at: "2026-01-01T00:00:00Z",
    },
  });

  it("says a live fallback once and stays quiet when it is replayed", () => {
    noticeRewindFallback(envelope(false));
    const live = lastToast();
    expect(live?.title).toBe("The rewind fell back to a fresh session");
    expect(live?.description).toBe(
      "The recorded rewind point could not be used. The next turn continues from a handoff of the kept conversation.",
    );

    noticeRewindFallback(envelope(true));
    expect(lastToast()?.id).toBe(live?.id);
  });
});

describe("queued messages", () => {
  const queued = (id: string, text: string) => ({
    message_id: id,
    text,
    attachments: [],
    queued_at: "2026-01-01T00:00:00.000Z",
    steerable: true,
    delivery_unknown: false,
  });

  /**
   * Seeds a running thread with rows in the queue cache and a summary that
   * counts them, the way the daemon publishes them.
   */
  const seedQueue = (overrides: Partial<ThreadSummary> = {}) => {
    const thread = {
      ...threadSummary({ threadId: "queue_thread", host: "queue_host" }),
      agent_state: "thinking" as const,
      queued_count: 2,
      queue_revision: 4,
      steer: true,
      ...overrides,
    };
    store.setState({
      ...getState(),
      hosts: {},
      localHostId: "queue_host",
      threads: { queue_thread: thread },
      threadSeqs: { ...getState().threadSeqs, queue_thread: 40 },
      queues: {
        queue_thread: {
          queued: [queued("qm_one", "first"), queued("qm_two", "second")],
          total: 2,
          revision: 4,
        },
      },
    });
  };

  const queueIds = (threadId: string) =>
    getState().queues[threadId]?.queued.map((message) => message.message_id) ?? [];

  beforeEach(() => {
    fake.request.mockClear();
    resetOutboxForTests();
    seedQueue();
    store.setState({
      ...getState(),
      connection: { ...getState().connection, status: "online" },
    });
  });

  it("hides a promoted message before the next queue page arrives", () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("missing queue");
    fake.request.mockImplementationOnce(() => new Promise(() => {}));
    syncQueueWithSummary({
      ...current,
      queued_count: 1,
      queue_revision: 5,
      active_turn_id: "turn_next",
      turn_controls: { promoted: "qm_one", stopping: false, queue_held: false, steer_ready: false },
    });
    expect(queueIds("queue_thread")).toEqual(["qm_two"]);
  });

  it("steers the oldest queued message and leaves the rest", () => {
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_two", "second")],
      total: 1,
      revision: 5,
      seq: 41,
    };

    expect(steerOldestQueued("queue_thread")).toBe(true);
    const body = fake.request.mock.calls[0]?.[0] as {
      type: string;
      message_id: string;
      action: { type: string };
    };
    expect(body.type).toBe("queue_message");
    expect(body.message_id).toBe("qm_one");
    expect(body.action.type).toBe("steer");
  });

  it("does not steer when nothing is queued", () => {
    seedQueue({ queued_count: 0 });
    store.setState({ ...getState(), queues: {} });
    expect(steerOldestQueued("queue_thread")).toBe(false);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("does not steer when no turn is running", () => {
    seedQueue({ agent_state: "rate_limited" });
    expect(steerOldestQueued("queue_thread")).toBe(false);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("steers a turn a limit paused but the daemon still reports as active", () => {
    seedQueue({ agent_state: "rate_limited", active_turn_id: "turn_running" });
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_two", "second")],
      total: 1,
      revision: 5,
      seq: 41,
    };
    expect(steerOldestQueued("queue_thread")).toBe(true);
    expect(fake.request).toHaveBeenCalled();
  });

  it("reports a declined queue steer from the daemon's typed answer", async () => {
    seedQueue({ active_turn_id: "turn_running" });
    const before = shownToasts().length;
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_two", "second"), queued("qm_one", "first")],
      total: 2,
      revision: 5,
      seq: 41,
      steer_declined: true,
    };

    expect(await steerQueuedMessage("queue_thread", "qm_two")).toBe(true);

    expect(shownToasts().slice(before)).toMatchObject([
      { variant: "info", title: "Queued first because the agent declined the steer" },
    ]);
    expect(queueIds("queue_thread")).toEqual(["qm_two", "qm_one"]);
  });

  it("reads a conflict worded like the old decline as an ordinary failure", async () => {
    seedQueue({ active_turn_id: "turn_running" });
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        protoError(
          "conflict",
          "The harness declined the steer. The message is first in the queue.",
        ),
        null,
      ),
    );

    expect(await steerQueuedMessage("queue_thread", "qm_two")).toBe(false);

    expect(lastToast()?.variant).toBe("error");
  });

  it("does not steer a harness without mid-turn input", () => {
    seedQueue({ steer: false });
    expect(steerOldestQueued("queue_thread")).toBe(false);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("reorders from the daemon's answer", async () => {
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_two", "second"), queued("qm_one", "first")],
      total: 2,
      revision: 5,
      seq: 41,
    };

    await moveQueuedMessage("queue_thread", "qm_two", "up");

    const body = fake.request.mock.calls[0]?.[0] as {
      type: string;
      action: { type: string; direction: string };
    };
    expect(body.type).toBe("queue_message");
    expect(body.action).toEqual({ type: "move", direction: "up" });
    expect(queueIds("queue_thread")).toEqual(["qm_two", "qm_one"]);
  });

  describe("the version of a message (ADR-325)", () => {
    const versioned = (text: string, revision: number) => ({ ...queued("qm_one", text), revision });
    const actions = () =>
      fake.request.mock.calls
        .map(([body]) => body as { type: string; expected_revision?: number })
        .filter((body) => body.type === "queue_message");
    const updated = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [],
      total: 0,
      revision: 5,
      seq: 41,
    };
    beforeEach(() => {
      fake.client.queueRevisions = true;
      fake.response.current = updated;
    });
    afterEach(() => {
      fake.client.queueRevisions = false;
    });

    it("goes with every action, zero as well", async () => {
      await editQueuedMessage("queue_thread", "qm_one", "words", [], 0);
      await sendQueuedNow("queue_thread", "qm_one", 1);
      await steerQueuedMessage("queue_thread", "qm_one", 2);
      await moveQueuedMessage("queue_thread", "qm_one", "up", 3);
      await removeQueuedMessage("queue_thread", "qm_one", 4);
      expect(actions().map((body) => body.expected_revision)).toEqual([0, 1, 2, 3, 4]);
    });

    it("is not sent to a daemon that does not compare it", async () => {
      fake.client.queueRevisions = false;
      await removeQueuedMessage("queue_thread", "qm_one", 4);
      expect(actions()[0]).not.toHaveProperty("expected_revision");
    });

    it("reads the queue after a conflict, says so, and asks nothing again", async () => {
      fake.request
        .mockRejectedValueOnce(new ReinRequestError(protoError("conflict", "changed"), null))
        .mockResolvedValueOnce({
          type: "thread_queue",
          thread_id: "queue_thread",
          queued: [versioned("their words", 1)],
          total: 1,
          next_offset: 1,
          revision: 6,
        });
      const answer = await editQueuedMessage("queue_thread", "qm_one", "mine", [], 0);
      expect(answer).toMatchObject({ text: "their words", revision: 1 });
      expect(actions()).toHaveLength(1);
      expect(getState().queues.queue_thread?.queued[0]?.text).toBe("their words");
      expect(lastToast()?.title).toBe("This message was changed somewhere else.");
    });

    const queueNow = (row: ReturnType<typeof queued> & { revision?: number }) => ({
      type: "thread_queue",
      thread_id: "queue_thread",
      queued: [row],
      total: 1,
      next_offset: 1,
      revision: 6,
    });

    it("says nothing of a change that is the person's own, from a Save without an answer", async () => {
      fake.request
        .mockRejectedValueOnce(new ReinRequestError(protoError("conflict", "changed"), null))
        .mockResolvedValueOnce(queueNow(versioned("mine", 1)));
      clearToasts();
      const answer = await editQueuedMessage("queue_thread", "qm_one", "mine", [], 0);
      expect(answer).toMatchObject({ text: "mine", revision: 1 });
      expect(toastsOnScreen()).toEqual([]);
    });

    it("says so where another device's words differ in their indentation alone", async () => {
      fake.request
        .mockRejectedValueOnce(new ReinRequestError(protoError("conflict", "changed"), null))
        .mockResolvedValueOnce(queueNow(versioned("go()", 1)));
      clearToasts();
      await editQueuedMessage("queue_thread", "qm_one", "  go()", [], 0);
      expect(toastsOnScreen()).toEqual(["This message was changed somewhere else."]);
    });

    it("is read first for a row from before the computer named versions", async () => {
      fake.request.mockResolvedValueOnce(queueNow(versioned("first", 7)));
      expect(await removeQueuedMessage("queue_thread", "qm_one")).toBe(true);
      expect(actions().map((body) => body.expected_revision)).toEqual([7]);
    });

    it.each([
      ["one with other words", versioned("their newer words", 7)],
      ["one that may have arrived", { ...versioned("first", 7), delivery_unknown: true }],
    ])("holds an action back where that row turns out to be %s", async (_, row) => {
      fake.request.mockResolvedValueOnce(queueNow(row));
      expect(await sendQueuedNow("queue_thread", "qm_one")).toBe(false);
      expect(actions()).toEqual([]);
      expect(lastToast()?.title).toBe("This message was changed somewhere else.");
    });

    it("holds it back where the row cannot be read", async () => {
      fake.request.mockRejectedValueOnce(new ReinRequestError(clientProto("internal", "closed")));
      expect(await removeQueuedMessage("queue_thread", "qm_one")).toBe(false);
      expect(actions()).toEqual([]);
      expect(lastToast()?.variant).toBe("error");
    });

    it("keeps the computer's own words where the message itself is as it was", async () => {
      fake.request
        .mockRejectedValueOnce(
          new ReinRequestError(protoError("conflict", "The turn ended."), null),
        )
        .mockResolvedValueOnce({
          type: "thread_queue",
          thread_id: "queue_thread",
          queued: [versioned("first", 0)],
          total: 1,
          next_offset: 1,
          revision: 6,
        });
      expect(await steerQueuedMessage("queue_thread", "qm_one", 0)).toBe(false);
      expect(lastToast()?.description).toBe("The turn ended.");
    });
  });

  it("asks the daemon to move a message and keeps its error off the queue", async () => {
    fake.request.mockRejectedValueOnce(new Error("no"));
    expect(await moveQueuedMessage("queue_thread", "qm_one", "down")).toBe(false);
    expect(queueIds("queue_thread")).toEqual(["qm_one", "qm_two"]);
  });

  it("ignores a queue reply older than the summary this client already has", async () => {
    // A newer summary moved the queue on; the reply describes the old one.
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");
    store.setState({
      ...getState(),
      threads: {
        queue_thread: { ...current, queue_revision: 6 },
      },
      queues: {
        queue_thread: { queued: [queued("qm_two", "second")], total: 1, revision: 6 },
      },
      threadSeqs: { queue_thread: 42 },
    });
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_one", "first"), queued("qm_two", "second")],
      total: 2,
      revision: 5,
      seq: 41,
    };

    await moveQueuedMessage("queue_thread", "qm_one", "down");

    expect(queueIds("queue_thread")).toEqual(["qm_two"]);
  });

  it("keeps newer rows when a no-op reply arrives", async () => {
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [],
      total: 0,
      revision: 0,
      seq: 0,
    };

    await moveQueuedMessage("queue_thread", "qm_one", "up");

    expect(queueIds("queue_thread")).toEqual(["qm_one", "qm_two"]);
    expect(getState().queues.queue_thread?.total).toBe(2);
  });

  it("fetches the queue in pages, separately from the summary", async () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");
    store.setState({
      ...getState(),
      queues: {},
      threads: {
        queue_thread: { ...current, queued_count: 2, queue_revision: 7 },
      },
    });
    fake.request
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_one", "first")],
        total: 2,
        next_offset: 1,
        revision: 7,
      }))
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_two", "second")],
        total: 2,
        next_offset: 2,
        revision: 7,
      }));

    await loadThreadQueue("queue_thread");

    const requests = fake.request.mock.calls.map((call) => (call[0] as { offset: number }).offset);
    expect(requests).toEqual([0, 1]);
    expect(queueIds("queue_thread")).toEqual(["qm_one", "qm_two"]);
    expect(getState().queues.queue_thread?.total).toBe(2);
  });
  it("names the turn it saw when a queued message is sent now", async () => {
    seedQueue({ active_turn_id: "turn_seen" });
    fake.response.current = {
      type: "queue_updated",
      thread_id: "queue_thread",
      queued: [queued("qm_two", "second")],
      total: 1,
      revision: 5,
      seq: 41,
    };

    await sendQueuedNow("queue_thread", "qm_one");

    const body = fake.request.mock.calls[0]?.[0] as {
      action: { type: string; turn_id: string | null };
    };
    expect(body.action).toEqual({ type: "send_now", turn_id: "turn_seen" });
  });

  it("restarts paging when the queue changes between two pages", async () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");
    store.setState({
      ...getState(),
      queues: {},
      threads: { queue_thread: { ...current, queued_count: 2, queue_revision: 7 } },
    });
    // A promotion lands between the pages: the second page belongs to a new
    // queue, so joining them would show rows that never stood next to each
    // other. The read starts over instead.
    fake.request
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_one", "first")],
        total: 2,
        next_offset: 1,
        revision: 7,
      }))
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_two", "second")],
        total: 1,
        next_offset: 1,
        revision: 8,
      }))
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_two", "second")],
        total: 1,
        next_offset: 1,
        revision: 8,
      }));

    await loadThreadQueue("queue_thread");

    const requests = fake.request.mock.calls.map((call) => (call[0] as { offset: number }).offset);
    expect(requests).toEqual([0, 1, 0]);
    expect(queueIds("queue_thread")).toEqual(["qm_two"]);
    expect(getState().queues.queue_thread?.revision).toBe(8);
  });

  it("refetches every page when a reply carries only the first one", async () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");
    store.setState({
      ...getState(),
      queues: {},
      threadSeqs: { queue_thread: 40 },
      threads: { queue_thread: { ...current, queued_count: 150, queue_revision: 5 } },
    });
    const rows = Array.from({ length: 150 }, (_, index) =>
      queued(`qm_${index}`, `message ${index}`),
    );
    // The daemon's pages carry the edit that just landed.
    const afterEdit = rows.map((message, index) =>
      index === 0 ? { ...message, text: "edited words" } : message,
    );
    fake.response.current = null;
    fake.request
      .mockResolvedValueOnce({
        type: "queue_updated",
        thread_id: "queue_thread",
        // A bounded reply: the first page of a much longer queue, with the
        // edited row in it.
        queued: rows.slice(0, 100),
        total: 150,
        revision: 5,
        seq: 41,
      })
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: afterEdit.slice(0, 100),
        total: 150,
        next_offset: 100,
        revision: 5,
      }))
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: afterEdit.slice(100),
        total: 150,
        next_offset: 150,
        revision: 5,
      }));

    await editQueuedMessage("queue_thread", "qm_0", "edited words", []);

    await vi.waitFor(() => expect(getState().queues.queue_thread?.total).toBe(150));
    expect(getState().queues.queue_thread?.queued).toHaveLength(150);
    const edited = getState().queues.queue_thread?.queued.find(
      (message) => message.message_id === "qm_0",
    );
    expect(edited?.text).toBe("edited words");
  });

  it("ignores a delayed summary whose revision is behind the rows it holds", () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");

    // Rows already loaded at revision 4; a summary written at revision 3 says
    // nothing waits. It is older news, not a reason to clear the rows (or end
    // the edit of a row that is still there).
    syncQueueWithSummary({ ...current, queued_count: 0, queue_revision: 3 });

    expect(queueIds("queue_thread")).toEqual(["qm_one", "qm_two"]);
    expect(getState().queues.queue_thread?.revision).toBe(4);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("steers into the turn the composer saw at the press, not the one running now", async () => {
    seedQueue({ active_turn_id: "turn_b" });
    fake.request.mockResolvedValueOnce({ type: "message_accepted", queued_message_id: null });

    await sendMessage("queue_thread", "about turn a", [], {
      steer: true,
      observedTurnId: "turn_a",
    });

    const request = fake.request.mock.calls.at(-1)?.[0] as { type: string; turn_id?: string };
    expect(request.type).toBe("send_message");
    // The daemon refuses a steer whose turn has ended; it never lands in B.
    expect(request.turn_id).toBe("turn_a");
  });

  it("reads the running turn when the caller names none", async () => {
    seedQueue({ active_turn_id: "turn_b" });
    fake.request.mockResolvedValueOnce({ type: "message_accepted", queued_message_id: null });

    await sendMessage("queue_thread", "into whatever runs", [], { steer: true });

    const request = fake.request.mock.calls.at(-1)?.[0] as { turn_id?: string };
    expect(request.turn_id).toBe("turn_b");
  });

  it("reports an unclear steer as possibly delivered and keeps the draft", async () => {
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        protoError("delivery_unclear", "the message may have reached the agent: timed out"),
        null,
      ),
    );

    const outcome = await sendMessage("queue_thread", "do not send this twice", [], {
      steer: true,
    });

    expect(outcome).toBe("unclear");
    const toasts = shownToasts();
    expect(toasts.at(-1)?.title).toBe("Delivered, or maybe not.");
    expect(toasts.at(-1)?.variant).toBe("info");
    const pending = getState().logs.queue_thread?.pending ?? [];
    expect(pending.at(-1)?.text).toBe("do not send this twice");
    expect(pending.at(-1)?.sending).toBe(false);
  });

  it("says a queued send may have landed rather than reporting it failed", async () => {
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(
        protoError("delivery_unclear", "the message may have reached the agent: timed out"),
        null,
      ),
    );

    const ok = await sendQueuedNow("queue_thread", "qm_two");

    expect(ok).toBe(false);
    const toast = lastToast();
    expect(toast?.title).toBe("Delivered, or maybe not.");
    expect(toast?.variant).toBe("info");
  });

  it("drops a queue reply that arrives after the summary says nothing waits", async () => {
    const current = getState().threads.queue_thread;
    if (!current) throw new Error("the queue test thread is missing");
    store.setState({
      ...getState(),
      queues: {
        queue_thread: {
          queued: [queued("qm_one", "first"), queued("qm_two", "second")],
          total: 2,
          revision: 4,
        },
      },
      threads: { queue_thread: { ...current, queued_count: 2, queue_revision: 4 } },
    });
    // A fetch for the two-message queue is in flight when the message starts:
    // the summary then says nothing waits, at a newer revision.
    fake.request.mockImplementationOnce(async () => ({
      type: "thread_queue",
      thread_id: "queue_thread",
      queued: [queued("qm_one", "first"), queued("qm_two", "second")],
      total: 2,
      next_offset: 2,
      revision: 4,
    }));
    const inflight = loadThreadQueue("queue_thread");
    syncQueueWithSummary({ ...current, queued_count: 0, queue_revision: 5 });

    await inflight;

    expect(queueIds("queue_thread")).toEqual([]);
    expect(getState().queues.queue_thread?.revision).toBe(5);
  });

  it("loads the queue when the thread it opens still has messages waiting", async () => {
    store.setState({ ...getState(), queues: {} });
    const summary = {
      ...threadSummary({ threadId: "queue_thread", host: "load_host_q" }),
      queued_count: 1,
      queue_revision: 9,
    };
    fake.request
      .mockResolvedValueOnce({
        type: "thread",
        summary,
        events: [],
        next_seq: 0,
        more: false,
      })
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_one", "first")],
        total: 1,
        next_offset: 1,
        revision: 9,
      }));

    await loadThread("queue_thread", 0);

    await vi.waitFor(() => expect(queueIds("queue_thread")).toEqual(["qm_one"]));
  });

  it("loads the queue for a thread list that still has messages waiting", async () => {
    seedHosts(["load_host_q"]);
    store.setState({ ...getState(), queues: {} });
    fake.request
      .mockImplementationOnce(async () => ({
        type: "threads",
        threads: [
          {
            ...threadSummary({ threadId: "queue_thread", host: "load_host_q" }),
            queued_count: 1,
            queue_revision: 9,
          },
        ],
      }))
      .mockImplementationOnce(async () => ({
        type: "thread_queue",
        thread_id: "queue_thread",
        queued: [queued("qm_one", "first")],
        total: 1,
        next_offset: 1,
        revision: 9,
      }));

    await loadThreads();

    await vi.waitFor(() => expect(queueIds("queue_thread")).toEqual(["qm_one"]));
  });
});

describe("a turn starting", () => {
  function started(summary: ThreadSummary): ThreadSummary | undefined {
    store.setState({ ...getState(), threads: { [summary.thread_id]: summary } });
    const next = applyEvent(getState(), {
      seq: 1,
      event: {
        type: "turn_started",
        thread_id: summary.thread_id,
        turn_id: "turn_1",
        started_at: "2026-01-01T00:01:00.000Z",
      },
    });
    return next.threads[summary.thread_id];
  }

  it("moves a current daemon's row to Working before the next summary lands", () => {
    const idle = {
      ...threadSummary({ threadId: "th_turn", host: "host_turn" }),
      tab: "done" as const,
      section: "active" as const,
      working: false,
    };
    const next = started(idle);
    expect(next?.working).toBe(true);
    expect(next && threadSection(next, Date.parse("2026-01-01T00:01:00.000Z"))).toBe("working");
  });

  it("leaves an older daemon's summary on its legacy tab", () => {
    const idle = {
      ...threadSummary({ threadId: "th_old", host: "host_turn" }),
      tab: "done" as const,
    };
    const next = started(idle);
    expect(next?.tab).toBe("working");
    expect(next?.working).toBeUndefined();
  });
});

describe("dragging and moving threads (T3's drop and Move up/down)", () => {
  const sent = () =>
    fake.request.mock.calls.map((call) => call[0] as { type: string; [key: string]: unknown });
  const flat = { workingSection: false, groupByProject: false };
  const order = (section: "pinned" | "active") =>
    inboxForState({ ...getState(), ...mergedRows(getState()) }, Date.now(), flat)[section].map(
      (thread) => thread.thread_id,
    );

  function seed(rows: Array<[string, Partial<ThreadSummary>]>, lifecycle = 3) {
    const state = getState();
    store.setState({
      ...state,
      threadLifecycle: lifecycle,
      pendingPatches: {},
      connection: { ...state.connection, status: "online" },
      ui: {
        ...state.ui,
        query: "",
        filter: { host: null, harness: null, needsAttention: false, unread: false },
      },
      threads: Object.fromEntries(
        rows.map(([threadId, patch]) => [
          threadId,
          {
            ...threadSummary({ threadId, host: "atlas" }),
            section: "active",
            created_at: "2026-01-01T00:00:00.000Z",
            ...patch,
          } as ThreadSummary,
        ]),
      ),
    });
  }

  beforeEach(() => {
    fake.response.current = { type: "ack" };
    fake.request.mockClear();
    fake.request.mockImplementation(async () => fake.response.current);
    resetThreadUndo();
    vi.stubGlobal("requestAnimationFrame", (callback: () => void) => setTimeout(callback, 0));
    vi.stubGlobal("cancelAnimationFrame", (handle: ReturnType<typeof setTimeout>) =>
      clearTimeout(handle),
    );
  });

  afterEach(() => {
    store.setState({
      ...getState(),
      threadLifecycle: 1,
      pendingPatches: {},
      connection: { ...getState().connection, status: "offline" },
    });
    resetThreadUndo();
    vi.unstubAllGlobals();
  });

  it("shows a reorder at once and keeps it until the summaries agree", async () => {
    seed([
      ["a", { active_order_key: "f" }],
      ["b", { active_order_key: "m" }],
      ["c", { active_order_key: "t" }],
    ]);
    expect(order("active")).toEqual(["a", "b", "c"]);
    let answer: (() => void) | null = null;
    fake.request.mockImplementation(
      () => new Promise((resolve) => (answer = () => resolve({ type: "ack" }))),
    );
    const done = moveThread("c", "up", flat);
    // Optimistic: c is above b before the daemon answers.
    expect(order("active")).toEqual(["a", "c", "b"]);
    const request = sent()[0];
    expect(request).toMatchObject({ type: "reorder_active_thread", thread_id: "c" });
    const key = request?.order_key as string;
    expect(key > "f" && key < "m").toBe(true);
    (answer as unknown as () => void)();
    expect(await done).toBe(true);
    // Answered, but the summary still has the old key: the patch holds.
    expect(getState().pendingPatches.c?.[0]?.done).toBe(true);
    expect(order("active")).toEqual(["a", "c", "b"]);
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        c: { ...(state.threads.c as ThreadSummary), active_order_key: key },
      },
    });
    expect(getState().pendingPatches).toEqual({});
    expect(order("active")).toEqual(["a", "c", "b"]);
  });

  it("rolls back when the daemon refuses", async () => {
    seed([
      ["a", { active_order_key: "f" }],
      ["b", { active_order_key: "m" }],
    ]);
    fake.request.mockImplementation(async () => {
      throw new ReinRequestError(protoError("invalid_request", "no"));
    });
    expect(await moveThread("b", "up", flat)).toBe(false);
    expect(getState().pendingPatches).toEqual({});
    expect(order("active")).toEqual(["a", "b"]);
  });

  it("pins at the drop position: the pin carries its key and the neighbours'", async () => {
    seed([
      ["p", { pinned: true, pinned_at: "2026-01-01T00:00:00Z", pin_order_key: "m" }],
      ["a", { active_order_key: "f" }],
    ]);
    const items = buildListItems({ pinned: ["p"], active: ["a"], settled: [] });
    // Slot 1: after the Pinned header, before p.
    const target = resolveDropTarget(items, "a", 1);
    expect(target?.section).toBe("pinned");
    if (!target) return;
    const plan = planDrop({
      activeKey: "a",
      activeSection: "active",
      target,
      pinnedOrder: ["p"],
      pinnedKeysById: new Map([["p", "m"]]),
      activeOrder: ["a"],
      activeKeysById: new Map([["a", "f"]]),
    });
    expect(await dropThread("a", plan, "pinned")).toBe(true);
    expect(sent()).toHaveLength(1);
    const [pin] = sent();
    expect(pin).toMatchObject({ type: "pin_thread", thread_id: "a", section_keys: [] });
    expect((pin?.order_key as string) < "m").toBe(true);
    expect(order("pinned")).toEqual(["a", "p"]);
  });

  it("unpins into Active with its key in one request, never asking first", async () => {
    setConfirmUnpin(true);
    seed([
      ["p", { pinned: true, pin_order_key: "m", pinned_at: "2026-01-01T00:00:00Z" }],
      ["a", { active_order_key: "f" }],
    ]);
    await dropThread(
      "p",
      {
        kind: "move-active",
        order: ["a", "p"],
        assignments: [{ id: "p", orderKey: "q" }],
        unpin: true,
        unsettle: false,
        unsnooze: false,
      },
      "active",
    );
    expect(sent()).toEqual([
      { type: "unpin_thread", thread_id: "p", placement: { order_key: "q" } },
    ]);
    // No confirmation, even with confirm-unpin on: a drag never asks (T3).
    expect(getState().ui.unpinConfirm).toBeNull();
    setConfirmUnpin(false);
  });

  it.each([
    ["a settled thread un-settles", { settled_override: "settled" as const }, "unsettle_thread"],
    [
      "a pinned, snoozed thread wakes and unpins",
      {
        pinned: true,
        pinned_at: "2026-01-01T00:00:00Z",
        snoozed_until: "2099-01-01T00:00:00Z",
      },
      "snooze",
    ],
  ])("%s into Active in one request", async (_label, patch, type) => {
    seed([
      ["x", patch],
      ["a", { active_order_key: "f" }],
    ]);
    await dropThread(
      "x",
      {
        kind: "move-active",
        order: ["a", "x"],
        assignments: [{ id: "x", orderKey: "q" }],
        unpin: "pinned" in patch,
        unsettle: "settled_override" in patch,
        unsnooze: "snoozed_until" in patch,
      },
      "active",
    );
    expect(sent()).toHaveLength(1);
    expect(sent()[0]).toMatchObject({ type, thread_id: "x", placement: { order_key: "q" } });
  });

  it("re-spreads the neighbours' keys in the same request, so a refusal leaves nothing half-done", async () => {
    // b and c have no keys, so a drop between them re-spreads all of Active.
    seed([
      ["p", { pinned: true, pin_order_key: "m", pinned_at: "2026-01-01T00:00:00Z" }],
      ["b", {}],
      ["c", {}],
    ]);
    const before = order("active");
    const plan = planDrop({
      activeKey: "p",
      activeSection: "pinned",
      target: {
        section: "active",
        pinnedOrder: [],
        activeOrder: [before[0] as string, "p", before[1] as string],
      },
      pinnedOrder: ["p"],
      pinnedKeysById: new Map([["p", "m"]]),
      activeOrder: before,
      activeKeysById: new Map(before.map((id) => [id, null])),
    });
    expect(plan.kind).toBe("move-active");
    // A daemon that would refuse any second request: there must not be one,
    // or the first would already have unpinned p for good.
    let calls = 0;
    fake.request.mockImplementation(async () => {
      calls += 1;
      if (calls > 1) throw new ReinRequestError(protoError("conflict", "a second step"));
      throw new ReinRequestError(protoError("conflict", "thread c is not in Active"));
    });
    expect(await dropThread("p", plan, "active")).toBe(false);
    // One request carried the unpin, p's key and both neighbours' keys;
    // nothing else was sent after the refusal.
    expect(sent()).toHaveLength(1);
    const [request] = sent();
    expect(request).toMatchObject({ type: "unpin_thread", thread_id: "p" });
    const placement = request?.placement as { order_key: string; section_keys: unknown[] };
    expect(placement.order_key).toBeTruthy();
    expect(placement.section_keys).toHaveLength(2);
    // The list shows every thread where it was.
    expect(getState().pendingPatches).toEqual({});
    expect(order("pinned")).toEqual(["p"]);
    expect(order("active")).toEqual(before);
    expect(getState().threads.p?.pinned).toBe(true);

    // Accepted, the same drop is still that one request.
    fake.request.mockClear();
    fake.request.mockImplementation(async () => {
      if (fake.request.mock.calls.length > 1) {
        throw new ReinRequestError(protoError("conflict", "a second step"));
      }
      return { type: "ack" };
    });
    expect(await dropThread("p", plan, "active")).toBe(true);
    expect(sent().map((body) => body.type)).toEqual(["unpin_thread"]);
    expect(order("active")[1]).toBe("p");
  });

  it("settles a thread dropped on Settled", async () => {
    seed([["a", { active_order_key: "f" }]]);
    expect(await dropThread("a", { kind: "settle" }, "settled")).toBe(true);
    expect(sent()).toEqual([{ type: "settle_thread", thread_id: "a" }]);
  });

  it("offers Move up and Move down only where the section keeps an order", () => {
    seed([
      ["p1", { pinned: true, pin_order_key: "f", pinned_at: "2026-01-01T00:00:00Z" }],
      ["p2", { pinned: true, pin_order_key: "m", pinned_at: "2026-01-01T00:00:00Z" }],
      ["a", { active_order_key: "f" }],
      ["s", { settled_override: "settled", section: "settled" }],
    ]);
    const now = Date.now();
    expect(moveContext(getState(), "p2", now, flat)?.orderedIds).toEqual(["p1", "p2"]);
    expect(moveContext(getState(), "a", now, flat)?.section).toBe("active");
    // The Working section orders Active by return time; group-by-project by send.
    expect(moveContext(getState(), "a", now, { ...flat, workingSection: true })).toBeNull();
    expect(moveContext(getState(), "a", now, { ...flat, groupByProject: true })).toBeNull();
    expect(moveContext(getState(), "p1", now, { ...flat, workingSection: true })?.section).toBe(
      "pinned",
    );
    expect(moveContext(getState(), "s", now, flat)).toBeNull();
  });

  it.each([
    ["older than ADR-056", 1],
    ["without the one-request drop", 2],
  ])("does nothing on a daemon %s", async (_label, lifecycle) => {
    seed(
      [
        ["a", { active_order_key: "f" }],
        ["b", { active_order_key: "m" }],
      ],
      lifecycle,
    );
    expect(threadArrangeSupported()).toBe(false);
    expect(moveContext(getState(), "b", Date.now(), flat)).toBeNull();
    expect(await moveThread("b", "up", flat)).toBe(false);
    expect(await dropThread("b", { kind: "settle" }, "settled")).toBe(false);
    expect(sent()).toEqual([]);
  });
});

describe("events the daemon does not journal", () => {
  it("never move a thread's log cursor, even when they name the thread", () => {
    // Sequence 43 was not delivered yet: the memory event only repeats it.
    const injected: Parameters<typeof applyEvent>[1] = {
      seq: 43,
      event: { type: "memory_changed", ids: [], reason: "injected", thread_id: "th_log" },
    };
    const live = { ...createThreadLog(), loaded: true, nextSeq: 42 };
    const state = getState();
    const loaded = { ...state, logs: { ...state.logs, th_log: live } };
    expect(applyEvent(loaded, injected)).toBe(loaded);

    // A log being read holds events by sequence, where it would hide the real 43.
    const loading = {
      ...state,
      logs: { ...state.logs, th_log: { ...live, loading: true, held: [] } },
    };
    expect(applyEvent(loading, injected)).toBe(loading);
  });
});

describe("host switches (ADR-057)", () => {
  const atlas = hostSummary("atlas");
  const ubuntu = { ...hostSummary("ubuntu"), name: "Ubuntu", platform: "wsl:Ubuntu" };

  function connectedTo(machineId: string | null) {
    store.setState({
      ...getState(),
      daemonMachineId: machineId,
      hostSwitches: {},
      daemonHosts: [atlas, ubuntu],
      hosts: { atlas, ubuntu },
    });
  }

  it("takes the daemon's new list when a switch changes it", () => {
    connectedTo("m_atlas");
    const next = applyEvent(getState(), {
      seq: 1,
      event: { type: "hosts_changed", hosts: [atlas, { ...ubuntu, enabled: true }] },
    });
    expect(Object.keys(next.hosts)).toEqual(["atlas", "ubuntu"]);

    // The daemon dropped the distro it was told is off.
    const dropped = applyEvent(next, {
      seq: 1,
      event: { type: "hosts_changed", hosts: [atlas] },
    });
    expect(Object.keys(dropped.hosts)).toEqual(["atlas"]);
  });

  it("hides a host switched off in Connect before the daemon catches up", () => {
    connectedTo("m_atlas");
    publishHostSwitches({ m_atlas: { "host:atlas": true, "wsl:Ubuntu": false } });
    expect(getState().hosts.ubuntu?.enabled).toBe(false);
    expect(getState().hosts.atlas?.enabled).toBe(true);

    // The daemon's own list, arriving later, keeps Connect's answer.
    store.setState(
      applyEvent(getState(), { seq: 1, event: { type: "hosts_changed", hosts: [atlas, ubuntu] } }),
    );
    expect(getState().hosts.ubuntu?.enabled).toBe(false);

    publishHostSwitches({ m_atlas: { "host:atlas": true, "wsl:Ubuntu": true } });
    expect(getState().hosts.ubuntu?.enabled).toBe(true);
  });

  it("applies only the connected machine's switches", () => {
    connectedTo("m_atlas");
    publishHostSwitches({ m_orion: { "wsl:Ubuntu": false } });
    expect(getState().hosts.ubuntu?.enabled).toBe(true);
  });
});

describe("a completed handshake", () => {
  const READY = {
    reconnected: false,
    hosts: [],
    localHostId: "atlas",
    daemonTimezone: "",
    threadLifecycle: 2,
    serverVersion: "test",
    selfUpdate: null,
    deviceId: "device_test",
    daemonMachineId: "m-atlas",
  };

  afterEach(() => {
    fake.active.current = null;
  });

  it("names the machine the client was built for, whatever is saved later", () => {
    fake.response.current = { type: "threads", threads: [] };
    const heard: unknown[] = [];
    const stop = onConnectionReady((ready) => heard.push(ready));
    fake.active.current = { machineId: "m-atlas" };
    restartConnection();
    fake.ready.current?.(READY);
    // Another machine was saved, but this client was built for atlas, and
    // its transport only ever dials atlas (ADR-115): its handshake is atlas's.
    fake.active.current = { machineId: "m-borealis" };
    fake.ready.current?.(READY);
    stop();

    expect(heard).toEqual([
      { machineId: "m-atlas", daemonMachineId: "m-atlas" },
      { machineId: "m-atlas", daemonMachineId: "m-atlas" },
    ]);
  });
});

/** A `Storage` that lives only for one test, standing in for the device's. */
function memoryStorage() {
  const values = new Map<string, string>();
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    removeItem: (key: string) => void values.delete(key),
    key: (index: number) => [...values.keys()][index] ?? null,
    get length() {
      return values.size;
    },
  };
}

describe("the send outbox (ADR-093)", () => {
  const threadId = "outbox_thread";
  type SendBody = {
    type: string;
    text?: string;
    client_message_id?: string;
    steer?: boolean;
  };
  const sends = () =>
    fake.request.mock.calls
      .map((call) => call[0] as SendBody)
      .filter((body) => body.type === "send_message");
  const pending = () => getState().logs[threadId]?.pending ?? [];
  const setConnection = (status: "online" | "offline") => {
    const state = getState();
    store.setState({ ...state, connection: { ...state.connection, status } });
  };
  const accepted = { type: "message_accepted", queued_message_id: null, unrecorded: false };
  /** Lets the outbox's awaited steps run. */
  const settle = async () => {
    for (let index = 0; index < 10; index += 1) await Promise.resolve();
  };
  const dropped = () => new ReinRequestError(clientProto("internal", "closed"), null);

  beforeEach(() => {
    fake.request.mockReset();
    fake.client.clientMessageIds = true;
    resetOutboxForTests();
    // A fresh device: nothing held from an earlier test.
    setHeldReplyStorageForTests(memoryStorage());
    store.setState({
      ...getState(),
      threads: { [threadId]: threadSummary({ threadId, host: "outbox_host" }) },
      logs: { [threadId]: { ...createThreadLog(), loaded: true } },
      daemonMachineId: null,
      // An earlier test's computer had another host.
      hosts: {},
      localHostId: "outbox_host",
    });
    fake.client.history = "run_1";
    fake.client.goesOn = [];
    setConnection("online");
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("says a message is too long instead of sending one the daemon would refuse", async () => {
    fake.request.mockResolvedValue(accepted);
    const outcome = await sendMessage(threadId, "x".repeat(9 * 1024 * 1024));

    expect(outcome).toBe("failed");
    expect(sends()).toHaveLength(0);
    expect(pending()).toHaveLength(0);
    expect(lastToast()?.title).toMatch(/too long to send/);
  });

  it("sends pasted code with the indentation of its first line", async () => {
    fake.request.mockResolvedValue(accepted);
    await sendMessage(threadId, "\n    if (a) {\n      b();\n    }\n");
    expect(sends()[0]?.text).toBe("    if (a) {\n      b();\n    }");
  });

  it("holds a message sent while offline and sends it once on reconnect", async () => {
    setConnection("offline");
    const outcome = await sendMessage(threadId, "written on the train");

    expect(outcome).toBe("queued");
    expect(sends()).toHaveLength(0);
    expect(pending()).toHaveLength(1);
    expect(pending()[0]).toMatchObject({ sending: true, waiting: true });

    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();

    expect(sends()).toHaveLength(1);
    const id = sends()[0]?.client_message_id;
    expect(id).toBeTruthy();
    expect(pending()[0]).toMatchObject({ id: `item_client_${id}`, sending: false, waiting: false });
  });

  describe("once a run of the daemon that may have lost the id answers (ADR-321)", () => {
    /** The answer is lost, and `run` is there as the connection comes back. */
    const loseAnswer = async (text: string, run: string) => {
      fake.request.mockImplementationOnce(async () => {
        setConnection("offline");
        throw dropped();
      });
      expect(await sendMessage(threadId, text)).toBe("queued");
      fake.request.mockResolvedValue(accepted);
      fake.client.history = run;
      setConnection("online");
      await settle();
    };

    it.each([
      [true, undefined],
      [false, expect.stringContaining("too old to say whether this arrived")],
    ])("says so where the daemon could not tell (it can: %s)", async (tellsRuns, why) => {
      fake.client.tellsRuns = tellsRuns;
      try {
        await loseAnswer("who has it", "run_2");
        expect(sends()).toHaveLength(1);
        expect(pending()).toMatchObject([{ unsent: true, uncertain: true, why }]);
      } finally {
        fake.client.tellsRuns = true;
      }
    });

    it("sends it no message that may have arrived, until the person asks", async () => {
      await loseAnswer("for the run before", "run_2");
      expect(sends()).toHaveLength(1);
      expect(pending()).toMatchObject([{ unsent: true, uncertain: true }]);

      retryUnsentMessage(threadId, pending()[0]?.id ?? "");
      await settle();
      const [first, second] = sends();
      expect(sends()).toHaveLength(2);
      expect(second?.client_message_id).not.toBe(first?.client_message_id);
    });

    it.each([
      ["the same run", "run_1", []],
      ["one that goes on from it, as after an ordinary restart", "run_2", ["run_1"]],
    ])("sends %s the same message under its id", async (_, run, goesOn) => {
      fake.client.goesOn = goesOn;
      await loseAnswer("after a short drop", run);
      const [first, second] = sends();
      expect(second?.client_message_id).toBe(first?.client_message_id);
      expect(pending()).toMatchObject([{ sending: false }]);
    });

    it("sends it one that never left", async () => {
      setConnection("offline");
      await sendMessage(threadId, "written while it was away");
      fake.request.mockResolvedValue(accepted);
      fake.client.history = "run_2";
      setConnection("online");
      await settle();
      expect(sends().map((body) => body.text)).toEqual(["written while it was away"]);
    });

    it.each([
      ["run_1", [], 2],
      ["run_2", ["run_1"], 2],
      ["run_2", [], 1],
    ])("goes by it also after the app was opened again (%s, %j)", async (run, goesOn, copies) => {
      fake.client.goesOn = goesOn;
      setHeldReplyStorageForTests(memoryStorage());
      fake.request.mockImplementationOnce(async () => {
        setConnection("offline");
        throw dropped();
      });
      await sendMessage(threadId, "sent by an earlier page");
      expect(heldReplies()).toEqual([
        expect.objectContaining({ maybeSent: true, sentTo: "run_1" }),
      ]);
      resetOutboxForTests();
      store.setState({
        ...getState(),
        logs: { [threadId]: { ...createThreadLog(), loaded: true } },
      });
      fake.client.history = run;
      fake.request.mockResolvedValue(accepted);
      restoreHeldReplies();
      setConnection("online");
      await settle();
      expect(sends()).toHaveLength(copies);
      if (copies === 1) expect(pending()).toMatchObject([{ unsent: true, uncertain: true }]);
    });

    it("is asked about right before a copy is written, too", async () => {
      fake.request.mockImplementationOnce(async () => {
        throw dropped();
      });
      vi.useFakeTimers();
      expect(await sendMessage(threadId, "waits in the client")).toBe("queued");
      let mayGo: (() => boolean) | undefined;
      fake.request.mockImplementationOnce(async (_body: unknown, options?: unknown) => {
        mayGo = (options as { isForDaemon: () => boolean }).isForDaemon;
        return new Promise(() => undefined);
      });
      await vi.advanceTimersByTimeAsync(5_000);
      expect(mayGo?.()).toBe(true);
      fake.client.history = "run_2";
      expect(mayGo?.()).toBe(false);
    });
  });

  it("sends nothing to an older computer at another host, when nothing else tells them apart", async () => {
    setConnection("offline");
    await sendMessage(threadId, "for the first host");
    // It names neither itself nor a journal, and is not the one the thread is on.
    store.setState({ ...getState(), localHostId: "elsewhere" });
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();
    expect(sends()).toEqual([]);
    expect(pending()).toMatchObject([{ unsent: true, uncertain: false }]);
  });

  it("says so when it cannot even be told which replies are kept", async () => {
    vi.useFakeTimers();
    setHeldReplyStorageForTests({
      ...memoryStorage(),
      get length(): number {
        throw new Error("the disk is gone");
      },
    });
    restoreHeldReplies();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(lastToast()?.title).toBe("Messages kept on this device can’t be read.");
    // What is written from now on goes.
    fake.request.mockResolvedValue(accepted);
    expect(await sendMessage(threadId, "after the wait")).toBe("sent");
  });

  it("sends nothing by itself that was written before it gave up on finding them", async () => {
    vi.useFakeTimers();
    setHeldReplyStorageForTests({
      ...memoryStorage(),
      get length(): number {
        throw new Error("the disk is gone");
      },
    });
    fake.request.mockResolvedValue(accepted);
    restoreHeldReplies();
    expect(await sendMessage(threadId, "during the wait")).toBe("queued");
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sends()).toEqual([]);
    expect(pending()).toMatchObject([{ text: "during the wait", unsent: true }]);
    expect(lastToast()?.description).toContain("Retry sends it");
  });

  it("leaves a message to its own answer that was on its way when it gave up", async () => {
    vi.useFakeTimers();
    const storage = memoryStorage();
    storage.setItem("rein.heldReplies.v1.host.other_thread.c_other", "{}");
    let isLost = false;
    setHeldReplyStorageForTests({
      ...storage,
      getItem: (key) => {
        if (key.includes("other_thread")) throw new Error("the disk is busy");
        return storage.getItem(key);
      },
      get length(): number {
        if (isLost) throw new Error("the disk is gone");
        return storage.length;
      },
    });
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    restoreHeldReplies();
    const sending = sendMessage(threadId, "on its way");
    await settle();
    expect(sends()).toHaveLength(1);
    isLost = true;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(lastToast()?.title).toBe("Messages kept on this device can’t be read.");
    expect(pending()).toMatchObject([{ text: "on its way", sending: true }]);
    expect(pending()[0]?.unsent).not.toBe(true);
    answer(accepted);
    expect(await sending).toBe("sent");
  });

  it("knows its own waiting message by its id, never by its words (ADR-325)", async () => {
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw dropped();
    });
    await sendMessage(threadId, "same words");
    const id = sends()[0]?.client_message_id;
    const queue = (client_message_id: string | undefined) =>
      store.setState({
        ...getState(),
        queues: {
          [threadId]: {
            queued: [{ message_id: "qm_1", client_message_id, text: "same words" } as never],
            total: 1,
            revision: 1,
          },
        },
      });
    // Somebody else's, with the same words: this one still waits.
    queue("theirs");
    expect(pending()).toHaveLength(1);
    // Its own row: it arrived, so it is neither shown twice nor sent again.
    queue(id);
    expect(pending()).toHaveLength(0);
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();
    expect(sends()).toHaveLength(1);
    store.setState({ ...getState(), queues: {} });
  });

  it("resends a send cut off in flight with the same id and shows it once", async () => {
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw dropped();
    });
    const toastsBefore = shownToasts().length;
    const outcome = await sendMessage(threadId, "mid-drop");

    // Not failed: the row stays as sending and the composer clears.
    expect(outcome).toBe("queued");
    expect(shownToasts()).toHaveLength(toastsBefore);
    expect(pending()).toHaveLength(1);
    expect(pending()[0]?.sending).toBe(true);

    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();

    const [first, second] = sends();
    expect(sends()).toHaveLength(2);
    expect(second?.client_message_id).toBe(first?.client_message_id);

    // The transcript row replaces exactly that optimistic row.
    const itemId = `item_client_${first?.client_message_id}`;
    store.setState(
      applyEvent(getState(), {
        seq: 50,
        event: {
          type: "item_completed",
          thread_id: threadId,
          turn_id: "turn_2",
          item: {
            kind: "message",
            item_id: itemId,
            role: "user",
            text: "mid-drop",
            attachments: [],
          },
        },
      } as EventEnvelope),
    );
    expect(pending()).toHaveLength(0);
  });

  describe("a steer whose answer was lost, once its turn is over (ADR-297)", () => {
    const held = () => readAllHeldReplies().flatMap((thread) => thread.replies);
    /** The steer leaves, the connection drops before its answer, and its turn ends. */
    const loseAnswer = async () => {
      setTurn("turn_1");
      fake.request.mockImplementationOnce(async () => {
        setConnection("offline");
        throw dropped();
      });
      const outcome = await sendMessage(threadId, "use the other API", [], {
        steer: true,
        observedTurnId: "turn_1",
      });
      expect(outcome).toBe("queued");
      expect(held()).toHaveLength(1);
      setTurn(null);
      return `item_client_${sends()[0]?.client_message_id}`;
    };
    const setTurn = (turn: string | null) => {
      const state = getState();
      const summary = state.threads[threadId];
      if (!summary) throw new Error("no thread");
      store.setState({
        ...state,
        lastSyncAt: 1,
        loadingThreads: false,
        savedData: null,
        threads: {
          ...state.threads,
          [threadId]: { ...summary, active_turn_id: turn } as ThreadSummary,
        },
      });
    };
    const arrive = (itemId: string) =>
      store.setState(
        applyEvent(getState(), {
          seq: 60,
          event: {
            type: "item_completed",
            thread_id: threadId,
            turn_id: "turn_1",
            item: {
              kind: "message",
              item_id: itemId,
              role: "user",
              text: "use the other API",
              attachments: [],
            },
          },
        } as EventEnvelope),
      );

    it("is over with when the transcript shows it before the reconnect is done", async () => {
      const itemId = await loseAnswer();
      arrive(itemId);
      setConnection("online");
      await settle();
      expect(pending()).toEqual([]);
      expect(held()).toEqual([]);
      expect(sends()).toHaveLength(1);
    });

    it("is over with when the transcript shows it only later", async () => {
      const itemId = await loseAnswer();
      setConnection("online");
      await settle();
      expect(pending()[0]).toMatchObject({ unsent: true, uncertain: true });
      expect(held()).toHaveLength(1);

      arrive(itemId);
      expect(pending()).toEqual([]);
      expect(held()).toEqual([]);
      expect(sends()).toHaveLength(1);
    });
  });

  it("still reports a real refusal as failed and keeps the draft", async () => {
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(protoError("not_found", "thread outbox_thread does not exist"), null),
    );

    const outcome = await sendMessage(threadId, "to nowhere");

    expect(outcome).toBe("failed");
    expect(pending()).toHaveLength(0);
    expect(lastToast()?.variant).toBe("error");
    expect(sends()).toHaveLength(1);
  });

  it("keeps a message refused after it was queued as Not sent, and retries it as a new message", async () => {
    setConnection("offline");
    await sendMessage(threadId, "refused later");
    fake.request.mockRejectedValueOnce(
      new ReinRequestError(protoError("conflict", "the agent is still starting"), null),
    );
    setConnection("online");
    await settle();

    expect(pending()[0]).toMatchObject({ text: "refused later", unsent: true, sending: false });
    expect(lastToast()?.variant).toBe("error");

    fake.request.mockResolvedValue(accepted);
    const localId = pending()[0]?.id ?? "";
    retryUnsentMessage(threadId, localId);
    await settle();

    const [refused, retried] = sends();
    expect(retried?.client_message_id).not.toBe(refused?.client_message_id);
    expect(pending()[0]).toMatchObject({ unsent: false, sending: false });
  });

  const refusal = (message: string) => new ReinRequestError(protoError("conflict", message), null);
  /** Holds the next send's answer until the test gives it. */
  const holdAnswer = () => {
    let answer: (value: unknown) => void = () => undefined;
    let refuse: (error: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve, reject) => {
          answer = resolve;
          refuse = reject;
        }),
    );
    return { answer: (value: unknown) => answer(value), refuse: (error: unknown) => refuse(error) };
  };
  const heldReplies = () => readAllHeldReplies().flatMap((thread) => thread.replies);

  it("keeps a refused message in the thread when the box has other words by then", async () => {
    const wire = holdAnswer();
    let inBox = true;
    const outcome = sendMessage(threadId, "first", [], { inBox: () => inBox });
    await settle();
    inBox = false;
    wire.refuse(refusal("the agent is still starting"));

    expect(await outcome).toBe("kept");
    expect(pending()).toEqual([
      expect.objectContaining({
        text: "first",
        unsent: true,
        why: "the agent is still starting",
      }),
    ]);
    // It is there after a reload too, once, and nothing sent it again.
    expect(heldReplies()).toEqual([expect.objectContaining({ text: "first", status: "refused" })]);
    expect(refusedSend(threadTarget(threadId).key, threadId)).toBeNull();
    expect(sends()).toHaveLength(1);
  });

  it("keeps the reason with a refused draft until the thread sends again", async () => {
    const reason = () => refusedSend(threadTarget(threadId).key, threadId)?.why ?? null;
    fake.request.mockRejectedValueOnce(refusal("no such model"));
    const outcome = await sendMessage(threadId, "draft", [], { inBox: () => true });
    expect(outcome).toBe("failed");
    expect(pending()).toEqual([]);
    expect(reason()).toBe("no such model");

    // A side chat or an app that writes to the thread says nothing about the box.
    fake.request.mockResolvedValue(accepted);
    await sendMessage(threadId, "from elsewhere");
    expect(reason()).toBe("no such model");
    await sendMessage(threadId, "draft", [], { inBox: () => true });
    expect(reason()).toBeNull();
  });

  it("says why on a row refused after it was queued, until it is sent again", async () => {
    setConnection("offline");
    await sendMessage(threadId, "refused later");
    fake.request.mockRejectedValueOnce(refusal("the agent is still starting"));
    setConnection("online");
    await settle();
    expect(pending()[0]?.why).toBe("the agent is still starting");
    fake.request.mockResolvedValue(accepted);
    retryUnsentMessage(threadId, pending()[0]?.id ?? "");
    expect(pending()[0]?.why).toBeUndefined();
    await settle();
  });

  const showInTranscript = (clientMessageId: string | undefined, text: string, seq: number) =>
    store.setState(
      applyEvent(getState(), {
        seq,
        event: {
          type: "item_completed",
          thread_id: threadId,
          turn_id: "turn_1",
          item: {
            kind: "message",
            item_id: `item_client_${clientMessageId}`,
            role: "user",
            text,
            attachments: [],
          },
        },
      } as EventEnvelope),
    );

  it("takes a message in the transcript for sent before its answer comes, once", async () => {
    const wire = holdAnswer();
    const outcome = sendMessage(threadId, "same words");
    await settle();
    // Another message with the same words says nothing about this one.
    showInTranscript("someone_else", "same words", 60);
    await settle();
    expect(pending()).toHaveLength(1);

    showInTranscript(sends()[0]?.client_message_id, "same words", 61);
    expect(await outcome).toBe("sent");
    expect(heldReplies()).toEqual([]);

    // The next one goes at once, and the late error of the first changes nothing.
    fake.request.mockResolvedValue(accepted);
    expect(await sendMessage(threadId, "next")).toBe("sent");
    const toasts = shownToasts().length;
    wire.refuse(dropped());
    await settle();
    expect(sends().map((body) => body.text)).toEqual(["same words", "next"]);
    expect(pending().map((row) => row.text)).toEqual(["next"]);
    expect(shownToasts()).toHaveLength(toasts);
  });

  it("waits for the answer to a steer, whatever the transcript shows", async () => {
    const wire = holdAnswer();
    let outcome: string | null = null;
    void sendMessage(threadId, "steer", [], { steer: true, observedTurnId: "turn_1" }).then(
      (result) => {
        outcome = result;
      },
    );
    await settle();
    showInTranscript(sends()[0]?.client_message_id, "steer", 60);
    await settle();
    expect(outcome).toBeNull();
    wire.answer(accepted);
    await settle();
    expect(outcome).toBe("sent");
  });

  it("asks again for held replies the browser refused to read, and sends each once", async () => {
    vi.useFakeTimers();
    const storage = memoryStorage();
    const getItem = storage.getItem;
    setHeldReplyStorageForTests(storage);
    setConnection("offline");
    await sendMessage(threadId, "A");
    await sendMessage(threadId, "B");
    resetOutboxForTests();
    store.setState({
      ...getState(),
      logs: { [threadId]: { ...createThreadLog(), loaded: true } },
    });
    storage.getItem = () => {
      throw new Error("the disk is busy");
    };
    restoreHeldReplies();
    expect(pending()).toEqual([]);
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();
    storage.getItem = getItem;
    vi.advanceTimersByTime(500);
    expect(pending().map((row) => row.text)).toEqual(["A", "B"]);
    await settle();
    await settle();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sends().map((body) => body.text)).toEqual(["A", "B"]);
  });

  /** A and B wait; the app starts again and cannot read A, for as long as `isBusy` says so. */
  const restartWithoutA = async (isBusy: () => boolean) => {
    const storage = memoryStorage();
    const getItem = storage.getItem;
    setHeldReplyStorageForTests(storage);
    setConnection("offline");
    await sendMessage(threadId, "A");
    await sendMessage(threadId, "B");
    resetOutboxForTests();
    store.setState({
      ...getState(),
      logs: { [threadId]: { ...createThreadLog(), loaded: true } },
    });
    storage.getItem = (key) => {
      const value = getItem(key);
      if (isBusy() && value?.includes('"text":"A"')) throw new Error("the disk is busy");
      return value;
    };
    fake.request.mockResolvedValue(accepted);
    restoreHeldReplies();
    setConnection("online");
    await settle();
  };

  it("sends nothing for a thread before its replies are all back, and then in their order", async () => {
    vi.useFakeTimers();
    let isBusy = true;
    await restartWithoutA(() => isBusy);
    // B is back, and so is what the person writes now. Neither overtakes A.
    const outcome = await sendMessage(threadId, "C");
    expect(outcome).toBe("queued");
    expect(pending().map((row) => row.text)).toEqual(["B", "C"]);
    expect(sends()).toEqual([]);

    isBusy = false;
    vi.advanceTimersByTime(500);
    expect(pending().map((row) => row.text)).toEqual(["A", "B", "C"]);
    for (let turn = 0; turn < 5; turn += 1) await settle();
    expect(sends().map((body) => body.text)).toEqual(["A", "B", "C"]);
  });

  it("holds no thread for good when a reply stays unreadable, sends nothing past it and says so", async () => {
    vi.useFakeTimers();
    let isBusy = true;
    await restartWithoutA(() => isBusy);
    await vi.advanceTimersByTimeAsync(5_500);
    expect(sends()).toEqual([]);
    expect(pending()[0]).toMatchObject({ text: "B", waiting: true });
    await vi.advanceTimersByTimeAsync(30_000);
    expect(sends()).toEqual([]);
    expect(pending()).toEqual([expect.objectContaining({ text: "B", unsent: true })]);
    expect(lastToast()?.title).toBe("A message kept on this device can’t be read.");
    expect(lastToast()?.description).toContain("Retry sends it");

    // What the person writes or asks for now goes.
    expect(await sendMessage(threadId, "C")).toBe("sent");
    retryUnsentMessage(threadId, pending()[0]?.id ?? "");
    await settle();
    expect(sends().map((body) => body.text)).toEqual(["C", "B"]);
    // A is still there for the next start.
    isBusy = false;
    expect(heldReplies()).toEqual([expect.objectContaining({ text: "A", status: "waiting" })]);
  });

  const fallbackToasts = () =>
    toast
      .getHistory()
      .filter(
        (entry) =>
          "title" in entry && entry.title === "Queued first because the agent declined the steer",
      );

  it("reports a declined steer queued first once and never resends it", async () => {
    vi.useFakeTimers();
    const earlier = fallbackToasts()[0];
    fake.request.mockResolvedValue({ ...accepted, queued_message_id: "declined" });
    const outcome = await sendMessage(threadId, "change direction", [], {
      steer: true,
      observedTurnId: "turn",
    });

    expect(outcome).toBe("sent");
    expect(pending()[0]).toMatchObject({ queuedId: "declined", sending: false });
    // One toast per title: a repeat replaces the earlier entry in place, so
    // the entry this send raised is a new object, not a second row.
    const raised = fallbackToasts();
    expect(raised).toHaveLength(1);
    expect(raised[0]).not.toBe(earlier);
    expect(raised[0]).toMatchObject({ type: "info" });
    await vi.advanceTimersByTimeAsync(120_000);
    expect(sends()).toHaveLength(1);
  });

  it("keeps a steer the agent has not read yet as its row, without a fallback note", async () => {
    const before = shownToasts().length;
    fake.request.mockResolvedValue({
      ...accepted,
      queued_message_id: "steering",
      steer_pending: true,
    });
    const outcome = await sendMessage(threadId, "change direction", [], {
      steer: true,
      observedTurnId: "turn",
    });

    expect(outcome).toBe("sent");
    expect(pending()[0]).toMatchObject({ queuedId: "steering", sending: false });
    expect(shownToasts().slice(before)).toEqual([]);
  });

  it("keeps an acknowledged row until the matching queue page arrives", async () => {
    fake.request.mockResolvedValueOnce({ ...accepted, queued_message_id: "row" });
    await sendMessage(threadId, "follow up");
    expect(pending().map((row) => row.text)).toEqual(["follow up"]);
    fake.request.mockResolvedValue({
      type: "thread_queue",
      revision: 2,
      total: 1,
      next_offset: 1,
      queued: [{ message_id: "row", text: "follow up" }],
    });
    await loadThreadQueue(threadId);
    expect(pending()).toEqual([]);
    expect(getState().queues[threadId]?.queued[0]?.message_id).toBe("row");
  });

  it("allows steers past a pending queue send while preserving steer order", async () => {
    let done!: () => void;
    fake.request
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            done = () => resolve(accepted);
          }),
      )
      .mockResolvedValue(accepted);
    const first = sendMessage(threadId, "queue");
    const one = sendMessage(threadId, "left", [], { steer: true, observedTurnId: "turn" });
    const two = sendMessage(threadId, "right", [], { steer: true, observedTurnId: "turn" });
    await settle();
    const seen = sends().map((body) => body.text);
    done();
    await Promise.all([first, one, two]);
    expect(seen).toEqual(["queue", "left", "right"]);
  });

  it("sends the outbox in order", async () => {
    setConnection("offline");
    await sendMessage(threadId, "one");
    await sendMessage(threadId, "two");
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();
    await settle();

    expect(sends().map((body) => body.text)).toEqual(["one", "two"]);
  });

  it("never resends to an older daemon; the reply may have been delivered", async () => {
    fake.client.clientMessageIds = false;
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw dropped();
    });

    const outcome = await sendMessage(threadId, "maybe landed");

    // Not failed: it may be in the thread already.
    expect(outcome).toBe("queued");
    setConnection("online");
    await settle();
    expect(sends()).toHaveLength(1);
    expect(pending()[0]).toMatchObject({ text: "maybe landed", unsent: true, uncertain: true });
  });

  it("re-checks the daemon reached after a reconnect before resending (an older build)", async () => {
    // The first socket's daemon deduplicates; the replacement's hello does not.
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      fake.client.clientMessageIds = false;
      throw dropped();
    });
    await sendMessage(threadId, "cut off");
    setConnection("online");
    await settle();

    expect(sends()).toHaveLength(1);
    expect(pending()[0]).toMatchObject({ unsent: true, uncertain: true });
  });

  it("never resends under the same id once an attempt may have reached an older daemon", async () => {
    // The first attempt goes to an older build and its answer is lost; the
    // daemon reached after the reconnect deduplicates, but cannot recognise
    // what the older one may have appended under an id of its own.
    fake.client.clientMessageIds = false;
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      fake.client.clientMessageIds = true;
      throw dropped();
    });
    await sendMessage(threadId, "old then new");
    setConnection("online");
    await settle();

    expect(sends()).toHaveLength(1);
    expect(pending()[0]).toMatchObject({ unsent: true, uncertain: true });
  });

  it("sends a may-have-been-delivered reply again only as a new message", async () => {
    fake.client.clientMessageIds = false;
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw dropped();
    });
    await sendMessage(threadId, "twice?");
    setConnection("online");
    await settle();
    fake.client.clientMessageIds = true;
    fake.request.mockResolvedValue(accepted);

    expect(retryUnsentMessage(threadId, pending()[0]?.id ?? "")).toBe(true);
    await settle();

    const [first, again] = sends();
    expect(again?.client_message_id).not.toBe(first?.client_message_id);
  });

  it("asks again under the same id when a deduplicating daemon fails internally", async () => {
    fake.request
      .mockRejectedValueOnce(new ReinRequestError(protoError("internal", "disk busy"), null))
      .mockResolvedValue(accepted);
    vi.useFakeTimers();

    const outcome = sendMessage(threadId, "try again");
    await vi.advanceTimersByTimeAsync(OUTBOX_RETRY_PAUSE_MS + 10);

    await expect(outcome).resolves.toBe("queued");
    const [first, second] = sends();
    expect(sends()).toHaveLength(2);
    expect(second?.client_message_id).toBe(first?.client_message_id);
    expect(pending()[0]).toMatchObject({ sending: false });
  });

  it("keeps the row as it is when Retry would overfill the outbox", async () => {
    vi.useFakeTimers();
    setConnection("offline");
    await sendMessage(threadId, "kept back");
    await vi.advanceTimersByTimeAsync(OUTBOX_GIVE_UP_MS + 10);
    const kept = pending()[0]?.id ?? "";
    for (let index = 0; index < OUTBOX_MAX_PER_THREAD; index += 1) {
      await sendMessage(threadId, `waiting ${index}`);
    }

    expect(retryUnsentMessage(threadId, kept)).toBe(false);
    expect(pending().find((message) => message.id === kept)).toMatchObject({ unsent: true });
    expect(lastToast()?.description).toContain("This one stays here");
  });

  /** A reload: memory is gone, the device's stored copies are not. */
  const reload = () => {
    resetOutboxForTests();
    store.setState({
      ...getState(),
      logs: { [threadId]: { ...createThreadLog(), loaded: true } },
    });
    restoreHeldReplies();
  };

  it("brings a held reply back after a reload and sends it once, under its id", async () => {
    setConnection("offline");
    await sendMessage(threadId, "reply A");
    const id = pending()[0]?.id;

    reload();

    expect(pending().map((message) => message.text)).toEqual(["reply A"]);
    expect(pending()[0]).toMatchObject({ id, sending: true, waiting: true });
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();

    expect(sends()).toHaveLength(1);
    expect(`item_client_${sends()[0]?.client_message_id}`).toBe(id);
    // Accepted: the stored copy is gone, so the next reload brings nothing.
    reload();
    expect(pending()).toHaveLength(0);
  });

  it("keeps two held replies across a reload, in order", async () => {
    setConnection("offline");
    await sendMessage(threadId, "first");
    await sendMessage(threadId, "second");

    reload();

    expect(pending().map((message) => message.text)).toEqual(["first", "second"]);
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await settle();
    await settle();
    expect(sends().map((body) => body.text)).toEqual(["first", "second"]);
  });

  it("never resends blindly a reply whose attempt was cut off by the app closing", async () => {
    // Held while offline, then sent to an older daemon that may append it, and
    // the app dies before any answer.
    fake.client.clientMessageIds = false;
    setConnection("offline");
    await sendMessage(threadId, "mid-flight");
    fake.request.mockImplementationOnce(() => new Promise(() => {}));
    setConnection("online");
    await settle();
    expect(sends()).toHaveLength(1);

    reload();
    fake.request.mockResolvedValue(accepted);
    await settle();

    expect(sends()).toHaveLength(1);
    expect(pending()[0]).toMatchObject({ text: "mid-flight", unsent: true, uncertain: true });
  });

  it("still sends a held reply on its own after the app was closed past the give-up window", async () => {
    vi.useFakeTimers();
    setConnection("offline");
    await sendMessage(threadId, "after a long close");
    // The app closes; three minutes pass before it opens again.
    resetOutboxForTests();
    vi.setSystemTime(Date.now() + OUTBOX_GIVE_UP_MS + 60_000);

    reload();
    expect(pending()[0]).toMatchObject({ text: "after a long close", waiting: true });
    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    await vi.advanceTimersByTimeAsync(10);

    expect(sends().map((body) => body.text)).toEqual(["after a long close"]);
    expect(pending()[0]?.unsent).toBeFalsy();
  });

  it("restores a reply that may have been delivered as that, never resending it", async () => {
    fake.client.clientMessageIds = false;
    fake.request.mockImplementationOnce(async () => {
      setConnection("offline");
      throw dropped();
    });
    await sendMessage(threadId, "maybe in");
    setConnection("online");
    await settle();

    reload();

    expect(pending()[0]).toMatchObject({ text: "maybe in", unsent: true, uncertain: true });
    await settle();
    expect(sends()).toHaveLength(1);
  });

  it("forgets a discarded reply's stored copy", async () => {
    vi.useFakeTimers();
    setConnection("offline");
    await sendMessage(threadId, "drop me");
    await vi.advanceTimersByTimeAsync(OUTBOX_GIVE_UP_MS + 10);
    discardUnsentMessage(threadId, pending()[0]?.id ?? "");

    reload();

    expect(pending()).toHaveLength(0);
  });

  it("gives up after two minutes offline and keeps the text with a Retry under the same id", async () => {
    vi.useFakeTimers();
    setConnection("offline");
    await sendMessage(threadId, "never reached");

    await vi.advanceTimersByTimeAsync(OUTBOX_GIVE_UP_MS + 10);

    expect(pending()[0]).toMatchObject({ text: "never reached", unsent: true });
    // An identical toast is updated in place, so look for it, not at the end.
    expect(shownToasts().map((toast) => toast.title)).toContain("A reply wasn’t sent.");
    expect(sends()).toHaveLength(0);

    fake.request.mockResolvedValue(accepted);
    setConnection("online");
    retryUnsentMessage(threadId, pending()[0]?.id ?? "");
    await vi.advanceTimersByTimeAsync(0);

    expect(sends()).toHaveLength(1);
    expect(`item_client_${sends()[0]?.client_message_id}`).toBe(pending()[0]?.id);
  });

  it("discards a Not sent message when asked", async () => {
    vi.useFakeTimers();
    setConnection("offline");
    await sendMessage(threadId, "let it go");
    await vi.advanceTimersByTimeAsync(OUTBOX_GIVE_UP_MS + 10);

    discardUnsentMessage(threadId, pending()[0]?.id ?? "");

    expect(pending()).toHaveLength(0);
  });
});

describe("tail-first thread reads (ADR-229)", () => {
  const threadId = "tail_thread";
  const entries = longThreadEvents(threadId, { turns: 6, deltasPerTurn: 3, toolsPerTurn: 1 });
  const cut =
    entries.find(({ event }) => event.type === "turn_completed" && event.turn_id === "turn_3")
      ?.seq ?? 0;
  const summary = threadSummary({ threadId, host: "tail_host" });
  const page = (events: typeof entries, extra: { earlier?: number } = {}) => ({
    type: "thread",
    summary,
    events,
    next_seq: events.at(-1)?.seq ?? 0,
    more: false,
    ...extra,
  });
  const turnIds = () =>
    (getState().logs[threadId]?.turns ?? [])
      .map((turn) => turn.id)
      .filter((id) => !id.startsWith("cue:"));

  beforeEach(() => {
    fake.response.current = null;
    fake.request.mockReset();
    fake.client.threadTail = true;
    seedHosts([]);
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-02-01T00:00:00Z"));
  });
  afterEach(() => {
    fake.client.threadTail = false;
    vi.useRealTimers();
  });

  it("opens at the newest turns, then puts the turns before in front", async () => {
    fake.request.mockResolvedValueOnce(
      page(
        entries.filter(({ seq }) => seq > cut),
        { earlier: cut + 1 },
      ),
    );
    await loadThread(threadId, 0, { fresh: true });
    expect(fake.request.mock.calls[0]?.[0]).toMatchObject({
      type: "get_thread",
      since_seq: 0,
      tail_turns: TAIL_TURNS,
    });
    expect(turnIds()).toEqual(["turn_4", "turn_5"]);
    expect(getState().logs[threadId]?.earlier).toBe(cut + 1);

    fake.request.mockResolvedValueOnce(page(entries.filter(({ seq }) => seq <= cut)));
    await loadEarlierTurns(threadId);
    expect(fake.request.mock.calls[1]?.[0]).toMatchObject({
      since_seq: 0,
      before_seq: cut + 1,
      tail_turns: TAIL_TURNS,
    });
    const log = getState().logs[threadId];
    expect(log?.earlier).toBeUndefined();
    expect(log?.loadingEarlier).toBeUndefined();
    expect(log?.turns).toEqual(foldEvents(createThreadLog(), entries).turns);
    expect(log?.nextSeq).toBe(entries.at(-1)?.seq);
  });

  it("reads the whole thread from a daemon that cannot read its tail", async () => {
    fake.client.threadTail = false;
    fake.request.mockResolvedValueOnce(page(entries));
    await loadThread(threadId, 0, { fresh: true });
    expect(fake.request.mock.calls[0]?.[0]).not.toHaveProperty("tail_turns");
    expect(getState().logs[threadId]?.earlier).toBeUndefined();
  });

  it("keeps the cut and offers a retry when the older page fails", async () => {
    fake.request.mockResolvedValueOnce(
      page(
        entries.filter(({ seq }) => seq > cut),
        { earlier: cut + 1 },
      ),
    );
    await loadThread(threadId, 0, { fresh: true });
    fake.request.mockRejectedValueOnce(new Error("offline"));
    await loadEarlierTurns(threadId);
    const log = getState().logs[threadId];
    expect(log?.earlierFailed).toBe(true);
    expect(log?.loadingEarlier).toBeUndefined();
    expect(log?.earlier).toBe(cut + 1);
    expect(turnIds()).toEqual(["turn_4", "turn_5"]);
  });

  it("drops an older page that a reload made stale", async () => {
    fake.request.mockResolvedValueOnce(
      page(
        entries.filter(({ seq }) => seq > cut),
        { earlier: cut + 1 },
      ),
    );
    await loadThread(threadId, 0, { fresh: true });
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const loading = loadEarlierTurns(threadId);
    // Meanwhile a reload read a newer tail with another cut.
    const reloaded = getState().logs[threadId];
    if (!reloaded) throw new Error("no log");
    store.setState({
      ...getState(),
      logs: {
        ...getState().logs,
        [threadId]: { ...reloaded, loadingEarlier: false, earlier: cut + 50 },
      },
    });
    answer(page(entries.filter(({ seq }) => seq <= cut)));
    await loading;
    expect(turnIds()).toEqual(["turn_4", "turn_5"]);
    expect(getState().logs[threadId]?.earlier).toBe(cut + 50);
  });

  const tail = () =>
    page(
      entries.filter(({ seq }) => seq > cut),
      { earlier: cut + 1 },
    );
  const last = entries.at(-1)?.seq ?? 0;
  const allTurns = ["turn_0", "turn_1", "turn_2", "turn_3", "turn_4", "turn_5"];
  /** Another device edited turn_1's prompt: turn_0 alone stands. */
  const rewind = {
    seq: last + 1,
    event: {
      type: "thread_rewound" as const,
      thread_id: threadId,
      before_item_id: "item_user_1",
      files_restored: false,
      at: "2026-02-01T00:00:00Z",
    },
  };
  function pendingAnswer() {
    let answer: (value: unknown) => void = () => undefined;
    let fail: (error: unknown) => void = () => undefined;
    fake.request.mockImplementationOnce(
      () =>
        new Promise((resolve, reject) => {
          answer = resolve;
          fail = reject;
        }),
    );
    return { answer: (value: unknown) => answer(value), fail: (error: unknown) => fail(error) };
  }

  it("reads its newest turns again when a live edit lands before them", async () => {
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    // The reload: the thread as it is now, the edit included.
    fake.request.mockResolvedValueOnce(page([...entries, rewind]));
    enqueueEventForTests(rewind);
    flushEvents();
    expect(fake.request).toHaveBeenCalledTimes(2);
    expect(fake.request.mock.calls[1]?.[0]).toMatchObject({
      type: "get_thread",
      since_seq: 0,
      tail_turns: TAIL_TURNS,
    });
    await vi.waitFor(() => expect(turnIds()).toEqual(["turn_0"]));
    const log = getState().logs[threadId];
    expect(log?.cached).toBeUndefined();
    expect(log?.earlier).toBeUndefined();
  });

  it("reads its newest turns again after a held edit it cannot place", async () => {
    const first = pendingAnswer();
    const loading = loadThread(threadId, 0, { fresh: true });
    enqueueEventForTests(rewind);
    flushEvents();
    expect(getState().logs[threadId]?.held).toHaveLength(1);
    fake.request.mockResolvedValueOnce(page([...entries, rewind]));
    first.answer(tail());
    await loading;
    await vi.waitFor(() => expect(turnIds()).toEqual(["turn_0"]));
    expect(fake.request).toHaveBeenCalledTimes(2);
  });

  it("never leaves the line loading when a catch-up lands over a failed older page", async () => {
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    const olderRead = pendingAnswer();
    const older = loadEarlierTurns(threadId);
    const catchUpRead = pendingAnswer();
    const catchUp = loadThread(threadId, getState().logs[threadId]?.nextSeq ?? 0);
    olderRead.fail(new Error("offline"));
    await older;
    catchUpRead.answer(page([]));
    await catchUp;
    const log = getState().logs[threadId];
    expect(log?.loading).toBe(false);
    expect(log?.loadingEarlier).toBeUndefined();
    expect(log?.earlier).toBe(cut + 1);

    fake.request.mockResolvedValueOnce(page(entries.filter(({ seq }) => seq <= cut)));
    await loadEarlierTurns(threadId);
    expect(turnIds()).toEqual(allTurns);
  });

  it("sets an older page aside while a catch-up runs, then offers it again", async () => {
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    const olderRead = pendingAnswer();
    const older = loadEarlierTurns(threadId);
    const catchUpRead = pendingAnswer();
    const catchUp = loadThread(threadId, getState().logs[threadId]?.nextSeq ?? 0);
    olderRead.answer(page(entries.filter(({ seq }) => seq <= cut)));
    await older;
    catchUpRead.answer(page([]));
    await catchUp;
    const log = getState().logs[threadId];
    expect(log?.loadingEarlier).toBeUndefined();
    expect(turnIds()).toEqual(["turn_4", "turn_5"]);
    fake.request.mockResolvedValueOnce(page(entries.filter(({ seq }) => seq <= cut)));
    await loadEarlierTurns(threadId);
    expect(turnIds()).toEqual(allTurns);
  });

  it("joins an older page onto a log a catch-up extended meanwhile", async () => {
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    const olderRead = pendingAnswer();
    const older = loadEarlierTurns(threadId);
    const extra = {
      seq: last + 1,
      event: {
        type: "item_completed" as const,
        thread_id: threadId,
        turn_id: "turn_5",
        item: {
          kind: "message" as const,
          item_id: "late_note",
          role: "assistant" as const,
          text: "one more thing",
          attachments: [],
        },
      },
    };
    fake.request.mockResolvedValueOnce(page([extra]));
    await loadThread(threadId, last);
    olderRead.answer(page(entries.filter(({ seq }) => seq <= cut)));
    await older;
    expect(turnIds()).toEqual(allTurns);
    const items = getState().logs[threadId]?.turns.flatMap((turn) => turn.items) ?? [];
    expect(items.some((item) => item.itemId === "late_note")).toBe(true);
    expect(getState().logs[threadId]?.nextSeq).toBe(last + 1);
  });

  it("keeps the kept logs within their budget once older turns join", async () => {
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    const other = foldEvents(
      { ...createThreadLog(), loaded: true },
      longThreadEvents("other_thread", { turns: 3, deltasPerTurn: 2, toolsPerTurn: 0 }),
    );
    store.setState({
      ...getState(),
      logs: { ...getState().logs, other_thread: other },
      ui: { ...getState().ui, route: { kind: "thread", threadId } },
    });
    setKeptLogsBudgetForTests(1);
    try {
      fake.request.mockResolvedValueOnce(page(entries.filter(({ seq }) => seq <= cut)));
      await loadEarlierTurns(threadId);
      expect(turnIds()).toEqual(allTurns);
      expect(getState().logs.other_thread).toBeUndefined();
    } finally {
      setKeptLogsBudgetForTests(null);
    }
  });

  it("reads older pages until Find's text turns up", async () => {
    const lower =
      entries.find(({ event }) => event.type === "turn_completed" && event.turn_id === "turn_1")
        ?.seq ?? 0;
    fake.request.mockResolvedValueOnce(tail());
    await loadThread(threadId, 0, { fresh: true });
    fake.request.mockResolvedValueOnce(
      page(
        entries.filter(({ seq }) => seq > lower && seq <= cut),
        { earlier: lower + 1 },
      ),
    );
    fake.request.mockResolvedValueOnce(page(entries.filter(({ seq }) => seq <= lower)));
    const wanted = "Prompt number 2:";
    await loadEarlierUntil(threadId, (turns) =>
      turns.some((turn) =>
        turn.items.some((item) => item.kind === "message" && item.text.startsWith(wanted)),
      ),
    );
    // One page held the match: the oldest is not read.
    expect(fake.request).toHaveBeenCalledTimes(2);
    expect(fake.request.mock.lastCall?.[0]).toMatchObject({ tail_turns: TAIL_TURNS });
    expect(turnIds()).toEqual(["turn_2", "turn_3", "turn_4", "turn_5"]);
    // Text that is nowhere reads to the thread's start, then stops.
    await loadEarlierUntil(threadId, () => false);
    expect(fake.request).toHaveBeenCalledTimes(3);
    expect(turnIds()).toEqual(allTurns);
    await loadEarlierUntil(threadId, () => false);
    expect(fake.request).toHaveBeenCalledTimes(3);
  });
});

describe("a search through a long thread's past", () => {
  const threadId = "deep_thread";
  const asked = () =>
    fake.request.mock.calls.map(([body]) => (body as { tail_turns?: number }).tail_turns);

  /** Answers every older page with nothing in it but a cut further down. */
  async function searchTo(pages: number, latencyMs: number | null): Promise<void> {
    fake.request.mockReset();
    let earlier = 1_000;
    fake.request.mockImplementation(async () => {
      earlier -= 100;
      const more = fake.request.mock.calls.length < pages;
      return {
        type: "thread_events",
        events: [],
        next_seq: 0,
        more: false,
        ...(more ? { earlier } : {}),
      };
    });
    const state = getState();
    store.setState({
      ...state,
      connection: { ...state.connection, transport: "direct", latencyMs },
      logs: { [threadId]: { ...createThreadLog(), loaded: true, earlier: 1_000 } },
    });
    await loadEarlierUntil(threadId, () => false);
  }

  afterEach(() => {
    const state = getState();
    store.setState({ ...state, logs: {}, connection: { ...state.connection, latencyMs: null } });
    fake.request.mockReset();
    fake.request.mockImplementation(async () => fake.response.current);
  });

  it("asks for twice as many turns each time, up to a limit", async () => {
    await searchTo(5, 20);
    expect(asked()).toEqual([20, 40, 80, 160, 160]);
  });

  it("keeps its pages small on a slow link", async () => {
    await searchTo(3, 900);
    expect(asked()).toEqual([TAIL_TURNS, TAIL_TURNS, TAIL_TURNS]);
  });
});

it("keeps notices from asking for attention, including older skipped hook checks", () => {
  const summary = threadSummary({ threadId: "thread_wait", host: "atlas" });
  const thread_id = summary.thread_id;
  const message = "A hook didn't answer in time, so it didn't check this action.";
  expect(summaryAfter(summary, { type: "system_notice", thread_id, message })).toBe(summary);
  const legacy = { type: "error", thread_id, message, hint: null, retryable: false } as const;
  expect(summaryAfter(summary, legacy)).toBe(summary);
  expect(summaryAfter(summary, { ...legacy, retryable: true }).needs_attention).toBe(true);
});

describe("a turn waiting for its CLI's update (ADR-227)", () => {
  const error = (message: string, retryable: boolean) =>
    ({ type: "error", thread_id: "thread_wait", message, hint: null, retryable }) as const;

  it("does not ask for attention, while a real failure does", () => {
    const summary = { ...threadSummary({ threadId: "thread_wait", host: "atlas" }) };
    const waiting = summaryAfter(
      summary,
      error(
        "Codex is being updated on this computer. This turn starts once the update finishes.",
        false,
      ),
    );
    expect(waiting.needs_attention).toBe(false);
    expect(waiting).toBe(summary);
    const failed = summaryAfter(
      summary,
      error(
        "The Codex update on this computer is still running, so this turn did not start.",
        true,
      ),
    );
    expect(failed.needs_attention).toBe(true);
  });
});

describe("leaving the IDE's own page", () => {
  const thread = threadSummary({ threadId: "ide_thread", host: "ide_host" });

  function openIde(threads: ThreadSummary[]): void {
    seedHosts(["ide_host"]);
    const state = getState();
    store.setState({
      ...state,
      threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
      ui: { ...state.ui, selectedThreadId: thread.thread_id },
    });
    navigate({ kind: "ide" });
    expect(getState().ui.layout.view).toBe("ide");
  }

  it("goes to the conversation whose project it shows", () => {
    openIde([thread]);
    store.setState({ ...getState(), ui: { ...getState().ui, panelMaximized: true } });
    setView("thread");
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "ide_thread" });
    expect(getState().ui.layout.view).toBe("thread");
    // The panel does not stay over it.
    expect(getState().ui.panelMaximized).toBe(false);
  });

  it("goes to the inbox when there is none", () => {
    openIde([]);
    setView("thread");
    expect(getState().ui.route).toEqual({ kind: "inbox" });
    expect(getState().ui.layout.view).toBe("thread");
  });
});

describe("a start at a plain address (ADR-062)", () => {
  afterEach(() => {
    fake.request.mockReset();
    fake.request.mockImplementation(async () => fake.response.current);
  });

  it("waits for its own computer when another one answers at that address", async () => {
    const setConnection = (status: "online" | "offline") => {
      const state = getState();
      store.setState({ ...state, connection: { ...state.connection, status } });
    };
    /** A daemon with this journal answers at the address. */
    const answers = (journalId: string) => {
      fake.client.computer = journalId === "jrn_first" ? 1 : 2;
      fake.ready.current?.({
        reconnected: false,
        hosts: [hostSummary("start_host")],
        localHostId: "start_host",
        daemonTimezone: "",
        threadLifecycle: 5,
        serverVersion: "test",
        selfUpdate: null,
        deviceId: "device_test",
        daemonMachineId: null,
        journalId,
        snapshotRequired: false,
        resumedFrom: null,
        followedThreads: null,
        daemonBootId: null,
      });
      setConnection("online");
    };
    const starts = () =>
      fake.request.mock.calls.filter(
        ([body]) => (body as { type: string }).type === "create_thread",
      );
    let isLost = true;
    fake.request.mockImplementation(async (body: unknown) => {
      const asked = body as { type: string; start_id: string };
      if (asked.type !== "create_thread") return { type: "threads", threads: [] };
      if (!isLost) {
        const summary = {
          ...threadSummary({ threadId: "th_first", host: "start_host" }),
          start_id: asked.start_id,
        };
        return { type: "thread_created", thread_id: "th_first", turn_id: "turn_1", summary };
      }
      setConnection("offline");
      throw new ReinRequestError(clientProto("internal", "closed"));
    });
    restartConnection();
    answers("jrn_first");
    const started = startThread({
      host: "start_host",
      harness: "claude_code",
      workspacePath: "/tmp/project",
      model: "default",
      prompt: "one draft",
      startId: "start-elsewhere",
    });
    await vi.waitFor(() => expect(starts()).toHaveLength(1));

    isLost = false;
    answers("jrn_second");
    // It says so instead of asking the second one.
    await vi.waitFor(
      () =>
        expect(shownToasts().map(({ description }) => description)).toContainEqual(
          expect.stringContaining("Another computer answers at this address"),
        ),
      { timeout: 5_000 },
    );
    expect(starts()).toHaveLength(1);
    expect(getState().pendingCreates).toMatchObject([{ startId: "start-elsewhere" }]);

    answers("jrn_first");
    expect(await started).toEqual({ ok: true });
    expect(starts()).toHaveLength(2);
    expect(getState().threads.th_first).toBeDefined();
  });
});
