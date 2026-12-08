// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { threadSummary } from "@/test/threadSummary";

/**
 * `startGlance`'s scheduler (ADR-118), driven with fake timers, a fake store
 * and a fake iOS shell. Each test loads the module afresh, since it keeps
 * whether it has started in module state.
 */

type FakeState = { threads: Record<string, ThreadSummary>; lastSyncAt: number | null };

const fake = vi.hoisted(() => ({
  store: null as unknown as {
    getState: () => FakeState;
    subscribe: (listener: () => void) => () => void;
    set: (next: Partial<FakeState>) => void;
  },
  shell: null as unknown as { invoke: ReturnType<typeof vi.fn> },
}));

vi.mock("@/lib/platform/push", () => ({ deviceAlertsPlatform: () => "ios" }));
vi.mock("@/features/demo/demoMode", () => ({ isDemoMode: () => false }));
vi.mock("@/lib/platform/tauri", () => ({ tauriInternals: () => fake.shell }));
vi.mock("@/lib/client/client", () => ({ APP_RESUMED_EVENT: "rein-app-resumed" }));
vi.mock("@/lib/store/appStore", () => ({
  get store() {
    return fake.store;
  },
}));

const RESUMED = "rein-app-resumed";

function makeStore(initial: FakeState) {
  let state = initial;
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    set: (next: Partial<FakeState>) => {
      state = { ...state, ...next };
      for (const listener of listeners) listener();
    },
  };
}

function makeShell(sync: () => Promise<unknown> = () => Promise.resolve()) {
  return {
    invoke: vi.fn((command: string) =>
      command === "glance_status"
        ? Promise.resolve({ widgets: true, liveActivities: true, liveActivitiesAllowed: true })
        : sync(),
    ),
  };
}

function working(id: string, title = `Thread ${id}`): ThreadSummary {
  return threadSummary({
    thread_id: id,
    title,
    section: "active",
    working: true,
    needs_attention: false,
    agent_state: "thinking",
    last_activity: "2026-12-08T11:00:00Z",
  });
}

function byId(...threads: ThreadSummary[]): Record<string, ThreadSummary> {
  return Object.fromEntries(threads.map((entry) => [entry.thread_id, entry]));
}

type SyncArgs = { snapshot: { at: number; rows: { id: string }[] }; liveActivity: boolean };

function syncs(): SyncArgs[] {
  return fake.shell.invoke.mock.calls
    .filter((call) => call[0] === "glance_sync")
    .map((call) => call[1] as SyncArgs);
}

/** Loads the module afresh and lets `startGlance` finish asking the shell what it can do. */
async function start() {
  vi.resetModules();
  const { startGlance } = await import("./glance");
  startGlance();
  await vi.advanceTimersByTimeAsync(0);
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(Date.parse("2026-12-08T12:00:00Z"));
  fake.store = makeStore({ threads: {}, lastSyncAt: null });
  fake.shell = makeShell();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("the glance scheduler", () => {
  it("writes a burst of thread updates once, a second after the first", async () => {
    fake.store.set({ threads: byId(working("a")), lastSyncAt: Date.now() });
    await start();
    // The current list was scheduled at start; more updates join that write.
    await vi.advanceTimersByTimeAsync(400);
    fake.store.set({ threads: byId(working("a"), working("b")) });
    await vi.advanceTimersByTimeAsync(400);
    fake.store.set({ threads: byId(working("a"), working("b"), working("c")) });
    await vi.advanceTimersByTimeAsync(199);
    expect(syncs()).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(syncs()).toHaveLength(1);
    expect(syncs()[0]?.snapshot.rows.map((row) => row.id)).toEqual(["a", "b", "c"]);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(syncs()).toHaveLength(1);
  });

  it("does not write again when only the time changed", async () => {
    fake.store.set({ threads: byId(working("a")), lastSyncAt: Date.now() });
    await start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(syncs()).toHaveLength(1);
    // A new list with the same rows, a minute later: `at` differs, nothing else.
    vi.setSystemTime(Date.now() + 60_000);
    fake.store.set({ threads: byId(working("a")) });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(syncs()).toHaveLength(1);
    // A changed title is news.
    fake.store.set({ threads: byId(working("a", "Renamed")) });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(syncs()).toHaveLength(2);
  });

  it("pushes nothing before the first thread list, even while a turn runs", async () => {
    // A thread event arrived before the list: the store has a working row
    // but has not synced, so an empty or partial snapshot would mislead.
    fake.store.set({ threads: byId(working("a")), lastSyncAt: null });
    await start();
    await vi.advanceTimersByTimeAsync(5_000);
    window.dispatchEvent(new Event(RESUMED));
    expect(syncs()).toHaveLength(0);
    // The list arrives: now it is written.
    fake.store.set({ threads: byId(working("a"), working("b")), lastSyncAt: Date.now() });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(syncs()).toHaveLength(1);
    expect(syncs()[0]?.snapshot.rows.map((row) => row.id)).toEqual(["a", "b"]);
  });

  it("writes at once on resume, even when nothing changed", async () => {
    fake.store.set({ threads: byId(working("a")), lastSyncAt: Date.now() });
    await start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(syncs()).toHaveLength(1);
    vi.setSystemTime(Date.now() + 120_000);
    window.dispatchEvent(new Event(RESUMED));
    expect(syncs()).toHaveLength(2);
    // It carries the new time, so the widget stops looking stale.
    expect(syncs()[1]?.snapshot.at).toBe(Date.now());
  });

  it("logs a refused write once, not on every write", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    fake.shell = makeShell(() => Promise.reject(new Error("no app group")));
    fake.store.set({ threads: byId(working("a")), lastSyncAt: Date.now() });
    await start();
    await vi.advanceTimersByTimeAsync(1_000);
    window.dispatchEvent(new Event(RESUMED));
    await vi.advanceTimersByTimeAsync(0);
    expect(syncs()).toHaveLength(2);
    expect(warn).toHaveBeenCalledTimes(1);
  });
});
