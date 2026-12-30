// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { EventEnvelope } from "@/lib/client/types";

/** A connection the test feeds events into by hand. */
const fake = vi.hoisted(() => {
  const events: Array<(envelope: EventEnvelope) => void> = [];
  const client = {
    request: async (body: { type: string }) =>
      body.type === "list_threads" ? { type: "threads", threads: [] } : { type: "ok" },
    onStatus: () => () => undefined,
    onEvent: (listener: (envelope: EventEnvelope) => void) => {
      events.push(listener);
      return () => undefined;
    },
    onReady: () => () => undefined,
    onHostUpdateAvailable: () => () => undefined,
    onHostLoad: () => () => undefined,
    onThreadGroupsChanged: () => () => undefined,
    onMachineAppearance: () => () => undefined,
    start() {},
    stop() {},
    seedCursor: () => undefined,
    cursor: () => ({ journalId: null, seq: 0 }),
    setBackground() {},
    isBackground: () => false,
    clientMessageIds: true,
    goesOnFrom: () => true,
    threadWatch: true,
    followThreads() {},
  };
  return { client, events };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({
    remote: false,
    secure: false,
    localSecure: false,
    mock: false,
    pairing: null,
    token: "t",
  }),
}));

vi.mock("@/lib/platform/phoneStart", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/phoneStart")>()),
  needsComputer: () => false,
}));

type Store = typeof import("./appStore");
let store: Store;
let visibility: DocumentVisibilityState = "visible";
let frames: Array<() => void> = [];

function emit(count: number, from = 1): void {
  for (let seq = from; seq < from + count; seq += 1) {
    for (const listener of fake.events) {
      // An event the projection does not know folds to nothing; the queue
      // is what is measured.
      listener({ seq, event: { type: "test_noop" } } as unknown as EventEnvelope);
    }
  }
}

beforeEach(async () => {
  vi.useFakeTimers();
  visibility = "visible";
  frames = [];
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => visibility,
  });
  // A frame runs only when the test draws one, as a hidden window never does.
  vi.stubGlobal("requestAnimationFrame", (callback: () => void) => frames.push(callback));
  vi.stubGlobal("cancelAnimationFrame", (handle: number) => {
    frames[handle - 1] = () => undefined;
  });
  fake.events.length = 0;
  vi.resetModules();
  store = await import("./appStore");
  store.startConnection();
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("folding live events", () => {
  it("waits for the next frame while the window is visible", () => {
    emit(10);
    expect(store.queuedEventCountForTests()).toBe(10);
    vi.advanceTimersByTime(1_000);
    expect(store.queuedEventCountForTests()).toBe(10);
    for (const frame of frames.splice(0)) frame();
    expect(store.queuedEventCountForTests()).toBe(0);
  });

  it("folds on a timer while the window is hidden, with no frame at all", () => {
    visibility = "hidden";
    emit(10);
    vi.advanceTimersByTime(store.HIDDEN_FLUSH_MS);
    expect(store.queuedEventCountForTests()).toBe(0);
    expect(frames).toHaveLength(0);
  });

  it("does not wait on a frame asked for before the window was hidden", () => {
    emit(1);
    expect(frames).toHaveLength(1);
    visibility = "hidden";
    emit(5, 2);
    vi.advanceTimersByTime(store.HIDDEN_FLUSH_MS);
    expect(store.queuedEventCountForTests()).toBe(0);
  });

  it("never lets a hidden window's queue pass its bound, even with timers held back", () => {
    visibility = "hidden";
    // A background window's timers can be held back for a minute: none runs.
    emit(20_000);
    expect(store.queuedEventCountForTests()).toBeLessThan(store.EVENT_QUEUE_FLUSH_AT);
  });

  it("folds a burst past the bound without waiting for a frame", () => {
    emit(store.EVENT_QUEUE_FLUSH_AT);
    vi.advanceTimersByTime(0);
    expect(store.queuedEventCountForTests()).toBe(0);
  });

  it("notes a mode the thread had between two others of one flush", async () => {
    const { heldTurnMode } = await import("./turnModes");
    let seq = 0;
    const says = (runtime_mode: string) => {
      seq += 1;
      const summary = {
        thread_id: "t",
        host: "atlas",
        harness: "opencode",
        title: "T",
        runtime_mode,
        active_turn_id: "turn_1",
        agent_state: "thinking",
        queued_count: 0,
        queue_revision: 0,
      };
      for (const listener of fake.events) {
        listener({
          seq,
          event: { type: "thread_upserted", ...summary },
        } as unknown as EventEnvelope);
      }
    };
    const held = () => heldTurnMode(store.fixedThreadId("t"));
    says("approval_required");
    store.flushEvents();
    expect(held()).toBeNull();
    // The window slept while somebody else went to Full access and back.
    says("full_access");
    says("approval_required");
    store.flushEvents();
    expect(held()).toBe("full_access");
  });

  it("begins anew with a turn that an older daemon only announces", async () => {
    const { heldTurnMode } = await import("./turnModes");
    let seq = 0;
    const event = (body: Record<string, unknown>) => {
      seq += 1;
      for (const listener of fake.events) {
        listener({ seq, event: { thread_id: "t", ...body } } as unknown as EventEnvelope);
      }
    };
    const says = (runtime_mode: string) =>
      event({
        type: "thread_upserted",
        host: "atlas",
        harness: "codex",
        title: "T",
        runtime_mode,
        agent_state: "thinking",
        queued_count: 0,
        queue_revision: 0,
      });
    const held = () => heldTurnMode(store.fixedThreadId("t"));
    says("full_access");
    says("approval_required");
    store.flushEvents();
    expect(held()).toBe("full_access");
    // The queued message's turn starts at once: the thread never looks idle.
    event({ type: "turn_started", turn_id: "u2", started_at: "2026-01-01T00:00:00Z" });
    says("approval_required");
    store.flushEvents();
    expect(held()).toBeNull();
  });
});
