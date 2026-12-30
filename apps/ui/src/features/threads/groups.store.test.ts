// @vitest-environment jsdom
/**
 * Thread groups across computers (ADR-145), on the real store with two fake
 * daemons: each group write reaches every online computer on its own, a
 * computer that is not online (or failed) is asked again once it is back,
 * and nothing is forgotten before that computer answered.
 */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, ThreadGroupRef, ThreadSummary } from "@/gen";
import type { EventEnvelope, ReadyInfo } from "@/lib/client/types";
import { installPopupStubs } from "@/test/popups";

type Body = { type: string; [key: string]: unknown };
type Answer = (body: Body) => unknown;
type FakeClient = {
  name: string;
  handlers: {
    status: Array<(snapshot: unknown) => void>;
    ready: Array<(info: ReadyInfo) => void>;
    groups: Array<(enabled: boolean) => void>;
  };
  requests: Body[];
  [key: string]: unknown;
};

const fake = vi.hoisted(() => {
  const made: FakeClient[] = [];
  const lists: Record<string, unknown[]> = {};
  /** Per computer: answers a request first, or returns undefined to fall through. */
  const overrides: Record<string, Answer | undefined> = {};
  function makeClient(name: string): FakeClient {
    const handlers = { status: [], event: [], ready: [], available: [], groups: [] } as {
      status: Array<(snapshot: unknown) => void>;
      event: Array<(envelope: EventEnvelope) => void>;
      ready: Array<(info: ReadyInfo) => void>;
      available: Array<(version: string | null) => void>;
      groups: Array<(enabled: boolean) => void>;
    };
    const requests: Body[] = [];
    let background = false;
    const client = {
      name,
      handlers,
      requests,
      request: async (body: Body) => {
        requests.push(body);
        const own = overrides[name]?.(body);
        if (own !== undefined) return own;
        if (body.type === "list_threads") return { type: "threads", threads: lists[name] ?? [] };
        if (body.type === "list_projects") return { type: "projects", projects: [] };
        return { type: "ok" };
      },
      onStatus: (listener: (snapshot: unknown) => void) => {
        handlers.status.push(listener);
        return () => undefined;
      },
      onEvent: (listener: (envelope: EventEnvelope) => void) => {
        handlers.event.push(listener);
        return () => undefined;
      },
      onReady: (listener: (info: ReadyInfo) => void) => {
        handlers.ready.push(listener);
        return () => undefined;
      },
      onHostUpdateAvailable: (listener: (version: string | null) => void) => {
        handlers.available.push(listener);
        return () => undefined;
      },
      onThreadGroupsChanged: (listener: (enabled: boolean) => void) => {
        handlers.groups.push(listener);
        return () => undefined;
      },
      onHostLoad: () => () => undefined,
      onMachineAppearance: () => () => undefined,
      replayReady(info: ReadyInfo) {
        for (const listener of handlers.ready) listener(info);
      },
      start: () => undefined,
      stop: () => undefined,
      seedCursor: () => undefined,
      cursor: () => ({ journalId: null, seq: 0 }),
      setBackground(on: boolean) {
        background = on;
      },
      isBackground: () => background,
      clientMessageIds: true,
      goesOnFrom: () => true,
      threadWatch: true,
      followThreads: () => undefined,
    };
    made.push(client as unknown as FakeClient);
    return client as unknown as FakeClient;
  }
  const toasts: Array<{ title: string; description?: string }> = [];
  /** How the Add project dialog's code arrives: never, or as a failed chunk. */
  const addProject = { load: "hang" as "hang" | "fail" };
  return { made, lists, overrides, makeClient, toasts, addProject };
});

// The Add project dialog's code never arrives, or fails: the real lazy
// wrapper shows its loading or failed frame, which is what is tested.
vi.mock("@/features/projects/AddProjectDialog", async () => {
  if (fake.addProject.load === "fail") throw new Error("chunk failed");
  await new Promise(() => undefined);
  return {};
});

vi.mock("@/lib/toast", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/lib/toast")>();
  return {
    ...real,
    pushToast: (input: Parameters<typeof real.pushToast>[0]) => {
      fake.toasts.push(input);
      return real.pushToast(input);
    },
  };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.makeClient("local"),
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

// The draft's computer picker as plain buttons: the tests below are about
// where a choice sends the draft, not the menu itself.
vi.mock("@/components/thread/CompactPicker", () => ({
  CompactPicker: ({
    groups,
    onChange,
  }: {
    groups: Array<{ options: Array<{ value: string; label: string; disabled?: boolean }> }>;
    onChange: (value: string) => void;
  }) =>
    createElement(
      "div",
      null,
      groups.flatMap((group) =>
        group.options.map((option) =>
          createElement(
            "button",
            {
              key: option.value,
              type: "button",
              disabled: option.disabled,
              onClick: () => onChange(option.value),
            },
            option.label,
          ),
        ),
      ),
    ),
}));

import type { ReinClient } from "@/lib/client/client";

type Store = typeof import("@/lib/store/appStore");
type Groups = typeof import("./groups");
let store: Store;
let groups: Groups;

const LAPTOP = "machine:m_laptop";
const T0 = "2026-12-13T08:00:00.000Z";
const T1 = "2026-12-13T09:00:00.000Z";
const T2 = "2026-12-13T10:00:00.000Z";
const T3 = "2026-12-13T11:00:00.000Z";

function host(hostId: string): HostSummary {
  return {
    host_id: hostId,
    name: hostId,
    platform: "linux",
    online: true,
    last_seen: T0,
    harnesses: ["claude_code"],
    latency_ms: null,
    path: null,
    enabled: true,
  };
}

function member(joined: string, name = "Beta", named = T0): { group: ThreadGroupRef } {
  return { group: { id: "g1", name, named_at: named, joined_at: joined } };
}

function thread(threadId: string, hostId: string, patch: Partial<ThreadSummary> = {}) {
  return {
    thread_id: threadId,
    parent_thread_id: null,
    host: hostId,
    harness: "claude_code",
    title: threadId,
    workspace_path: "~/code",
    model: "m",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: T0,
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
    },
    unread: false,
    needs_attention: false,
    pending_guest_requests: 0,
    queued_count: 0,
    section: "active",
    order_key: "m",
    pin_order_key: null,
    settled_at: null,
    unsettled_at: null,
    auto_settle: true,
    ...patch,
  } as unknown as ThreadSummary;
}

function ready(hostId: string, machineId: string): ReadyInfo {
  return {
    reconnected: false,
    hosts: [host(hostId)],
    localHostId: hostId,
    daemonTimezone: "",
    threadLifecycle: 3,
    threadGroups: true,
    ungroupMembers: true,
    serverVersion: "test",
    selfUpdate: null,
    deviceId: "device_test",
    daemonMachineId: machineId,
    journalId: null,
    snapshotRequired: false,
    resumedFrom: null,
    alwaysOn: null,
    followedThreads: null,
    daemonBootId: null,
  };
}

const online = () => ({
  status: "online",
  attempt: 0,
  transport: "direct",
  lastConnectedAt: Date.now(),
  lastEventAt: null,
  latencyMs: null,
  error: null,
});

/** The newest client of that name: a second window's, once there is one. */
function clientNamed(name: string): FakeClient {
  const found = [...fake.made].reverse().find((client) => client.name === name);
  if (!found) throw new Error(`no client ${name}`);
  return found;
}

async function settle(): Promise<void> {
  for (let index = 0; index < 8; index += 1) await Promise.resolve();
  store.flushEvents();
}

function setStatus(name: string, status: string): void {
  for (const listener of clientNamed(name).handlers.status) listener({ ...online(), status });
}

/** The laptop comes back: online, its hello, its list. */
async function laptopBack(): Promise<void> {
  setStatus("laptop", "online");
  for (const listener of clientNamed("laptop").handlers.ready) {
    listener(ready("host_laptop", "m_laptop"));
  }
  await settle();
  await settle();
}

const sent = (name: string, type: string) =>
  clientNamed(name).requests.filter((body) => body.type === type);

function group() {
  const found = groups.groupById("g1");
  if (!found) throw new Error("no group g1");
  return found;
}

beforeAll(installPopupStubs);

beforeEach(async () => {
  window.localStorage.clear();
  window.history.replaceState(null, "", "/");
  fake.made.length = 0;
  fake.toasts.length = 0;
  for (const key of Object.keys(fake.overrides)) delete fake.overrides[key];
  await boot();
});

/**
 * A window of the app (fresh modules, sharing this device's storage): the
 * desktop in front and the laptop kept, both online and listed.
 */
async function boot(): Promise<void> {
  vi.resetModules();
  store = await import("@/lib/store/appStore");
  groups = await import("./groups");
  // The laptop's member joined first, so it leads the group.
  fake.lists.local = [thread("t_desk", "host_desk", member(T2))];
  fake.lists.laptop = [thread("t_lap", "host_laptop", member(T1))];
  store.startConnection();
  setStatus("local", "online");
  for (const listener of clientNamed("local").handlers.ready) {
    listener(ready("host_desk", "m_desk"));
  }
  await settle();
  store.keepMachine(
    LAPTOP,
    { name: "Laptop" },
    () => fake.makeClient("laptop") as unknown as ReinClient,
  );
  await laptopBack();
}

afterEach(() => {
  stopSync?.();
  stopSync = null;
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

let stopSync: (() => void) | null = null;

/** The app's own sync, as App.tsx runs it: nothing below calls sync by hand. */
function runSync(): void {
  stopSync = groups.startThreadGroupSync();
}

/** Moves this device's clock on, so a reconnect is later than the list before it. */
function later(ms = 1_000): void {
  vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
  vi.setSystemTime(Date.now() + ms);
}

/** Every pin or unpin the laptop was asked for, whichever request carried it. */
const pinsTo = (name: string) =>
  clientNamed(name).requests.filter((body) =>
    ["pin_thread", "unpin_thread", "pin_group_member"].includes(body.type),
  );

describe("thread group writes across computers (ADR-145)", () => {
  it("lists one group across both computers, the laptop's member first", () => {
    expect(group().members.map((row) => row.title)).toEqual(["t_lap", "t_desk"]);
  });

  it("renames on the online computer at once and on a reconnecting one when it is back", async () => {
    setStatus("laptop", "reconnecting");
    expect(await groups.renameThreadGroup(group(), "Launch")).toBe(true);
    // The laptop leads the group, and still does not hold up the desktop.
    expect(sent("local", "rename_thread_group")).toEqual([
      expect.objectContaining({ group: expect.objectContaining({ id: "g1", name: "Launch" }) }),
    ]);
    expect(sent("laptop", "rename_thread_group")).toEqual([]);
    expect(groups.pendingGroupWrites()).toEqual([
      expect.objectContaining({ kind: "rename", machine: LAPTOP }),
    ]);

    await laptopBack();
    groups.syncThreadGroups();
    await settle();
    expect(sent("laptop", "rename_thread_group")).toEqual([
      expect.objectContaining({ group: expect.objectContaining({ name: "Launch" }) }),
    ]);
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  it("never makes a waiting change on the computer paired in the first one's place", async () => {
    const { setKeptDataTarget } = await import("@/lib/store/refusals");
    const pairedWith = (key: string) =>
      setKeptDataTarget((machine) => (machine === "local" ? `paired:${key}` : machine));
    pairedWith("a");
    setStatus("local", "reconnecting");
    await groups.renameThreadGroup(group(), "Launch");
    expect(groups.pendingGroupWrites()).toHaveLength(1);
    // A sync sends what this lists, and nothing else that waits.
    pairedWith("b");
    expect(groups.pendingGroupWrites()).toEqual([]);
    // Nor does a change for the new one take its place.
    await groups.renameThreadGroup(group(), "Landing");
    expect(groups.pendingGroupWrites()).toHaveLength(1);
    // The first computer is paired again: it is still waiting for it.
    pairedWith("a");
    expect(groups.pendingGroupWrites()).toEqual([
      expect.objectContaining({ group: expect.objectContaining({ name: "Launch" }) }),
    ]);
  });

  it("renames nothing on a computer paired in the next one's place while another is asked", async () => {
    const { setKeptDataTarget } = await import("@/lib/store/refusals");
    const pairedWith = (key: string) =>
      setKeptDataTarget((machine) => (machine === "local" ? `paired:${key}` : machine));
    pairedWith("a");
    let answer: (value: unknown) => void = () => undefined;
    fake.overrides.laptop = (body) =>
      body.type === "rename_thread_group"
        ? new Promise((resolve) => {
            answer = resolve;
          })
        : undefined;
    const renaming = groups.renameThreadGroup(group(), "Launch");
    await settle();
    expect(sent("laptop", "rename_thread_group")).toHaveLength(1);
    pairedWith("b");
    answer({ type: "thread_group_changed", threads: 1 });
    await renaming;
    expect(sent("local", "rename_thread_group")).toEqual([]);
    expect(groups.pendingGroupWrites()).toEqual([]);
    // It waits for the computer it was meant for.
    pairedWith("a");
    expect(groups.pendingGroupWrites()).toMatchObject([
      { kind: "rename", machine: "local", group: { id: "g1", name: "Launch" } },
    ]);
  });

  it("takes back a pin that waits for a directly paired computer", async () => {
    const { setKeptDataTarget } = await import("@/lib/store/refusals");
    setKeptDataTarget((machine) => (machine === "local" ? "paired:a" : machine));
    setStatus("local", "reconnecting");
    const desk = group().members.filter((row) => row.title === "t_desk");
    await groups.pinThreadGroup(group(), desk, true);
    expect(groups.pendingGroupWrites()).toEqual([expect.objectContaining({ pin: true })]);
    // Its row is not pinned yet; that it will be is what counts.
    expect(groups.pinnedMembers(group()).map((row) => row.title)).toEqual(["t_desk"]);
    await groups.unpinThreadGroup(group());
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  it("holds back a change an older build left without saying whose it is", async () => {
    const left = (machine: string) => ({
      kind: "ungroup",
      machine,
      groupId: "g_old",
      joinedBefore: T2,
      id: `old.${machine}`,
      at: Date.now(),
    });
    for (const machine of ["local", "wsl:Ubuntu", LAPTOP]) {
      window.localStorage.setItem(
        `rein.threadGroups.pending:ungroup:${machine}:g_old`,
        JSON.stringify(left(machine)),
      );
    }
    await boot();
    const waiting = () => groups.pendingGroupWrites().map((write) => write.machine);
    // Every key names its computer, and `local` is this device's own daemon.
    expect(waiting().sort()).toEqual(["local", LAPTOP, "wsl:Ubuntu"]);
    // But any pairing can be `local`.
    const { setKeptDataTarget } = await import("@/lib/store/refusals");
    setKeptDataTarget((machine) => (machine === "local" ? "paired:b" : machine));
    expect(waiting().sort()).toEqual([LAPTOP, "wsl:Ubuntu"]);
    expect(
      window.localStorage.getItem("rein.threadGroups.pending:ungroup:local:g_old"),
    ).not.toBeNull();
  });

  it("goes on to the next computer when one fails, and asks the failed one again later", async () => {
    fake.overrides.laptop = (body) => {
      if (body.type === "rename_thread_group") throw new Error("disk full");
      return undefined;
    };
    expect(await groups.renameThreadGroup(group(), "Launch")).toBe(false);
    expect(sent("laptop", "rename_thread_group")).toHaveLength(1);
    expect(sent("local", "rename_thread_group")).toHaveLength(1);
    expect(groups.pendingGroupWrites()).toEqual([
      expect.objectContaining({ kind: "rename", machine: LAPTOP }),
    ]);
  });

  it("sends a computer that missed a rename the newest name", async () => {
    fake.lists.local = [thread("t_desk", "host_desk", member(T2, "Launch", T2))];
    for (const listener of clientNamed("local").handlers.ready) {
      listener(ready("host_desk", "m_desk"));
    }
    await settle();
    await settle();
    groups.syncThreadGroups();
    await settle();
    expect(sent("laptop", "rename_thread_group")).toEqual([
      {
        type: "rename_thread_group",
        group: { id: "g1", name: "Launch", named_at: T2 },
      },
    ]);
    expect(sent("local", "rename_thread_group")).toEqual([]);
  });

  it("ungroups up to the newest join even when two joins differ only below a millisecond", async () => {
    // An older daemon stamped microseconds; `Date.parse` would call these equal.
    const early = "2026-12-13T10:00:00.123100Z";
    const late = "2026-12-13T10:00:00.123900Z";
    fake.lists.local = [
      // The tie on milliseconds lists the earlier one first.
      thread("t_a", "host_desk", member(early)),
      thread("t_b", "host_desk", member(late)),
    ];
    for (const listener of clientNamed("local").handlers.ready) {
      listener(ready("host_desk", "m_desk"));
    }
    await settle();
    await settle();
    expect(await groups.ungroupThreadGroup(group())).toBe(true);
    expect(sent("local", "ungroup_threads")).toEqual([
      { type: "ungroup_threads", group_id: "g1", joined_before: late },
    ]);
  });

  describe("while a join is still on its way", () => {
    let answer: (value: unknown) => void = () => undefined;
    const beta = { id: "g1", name: "Beta", named_at: T0 };
    /** The thread as its computer has it once the join was answered. */
    let there: Partial<ThreadSummary>;

    beforeEach(() => {
      there = member(T3);
      store.upsertThreadOn(store.getState().focus, thread("t_new", "host_desk"));
      fake.overrides.local = (body) => {
        if (body.type === "get_thread") {
          const summary = thread("t_new", "host_desk", there);
          return { type: "thread", summary, events: [], next_seq: 1 };
        }
        return body.type === "set_thread_group" && body.group !== null
          ? new Promise((resolve) => {
              answer = resolve;
            })
          : undefined;
      };
    });
    const ungroups = () => sent("local", "ungroup_threads").map((body) => body.joined_before);

    it("ungroups by the time the daemon gave, never this device's own", async () => {
      // This device's clock is years ahead of the desktop's.
      vi.useFakeTimers({ toFake: ["Date"] });
      vi.setSystemTime(Date.parse("2030-01-01T00:00:00Z"));
      const joining = groups.setThreadsGroup(["t_new"], beta);
      expect(group().members.map((row) => row.title)).toContain("t_new");
      const leaving = groups.ungroupThreadGroup(group());
      await settle();
      // The ungroup was pressed after the join, and goes after it.
      expect(sent("local", "ungroup_threads")).toEqual([]);
      answer({ type: "ack" });
      await Promise.all([joining, leaving]);
      // The one that was joining goes by its own join, as its computer stamped it.
      expect(sent("local", "ungroup_threads")).toEqual([
        { type: "ungroup_threads", group_id: "g1", joined_before: T2 },
        // That thread alone: another device may have added others in between.
        { type: "ungroup_threads", group_id: "g1", joined_before: T3, thread_ids: ["t_new"] },
      ]);
      expect(sent("local", "set_thread_group").map((body) => body.group)).toEqual([beta]);
    });

    it("keeps the one that was joining, in sight, on a computer that cannot be asked for it alone", async () => {
      store.patchMachine(store.getState().focus, () => ({ ungroupMembers: false }));
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      expect(groups.groupOfRow("t_new")).toBe("g1");
      expect(groups.groupOfRow("t_desk")).toBeNull();
      await settle();
      answer({ type: "ack" });
      await Promise.all([joining, leaving]);
      expect(ungroups()).toEqual([T2]);
    });

    it("tries again for the one that was joining, by its own join, when only its request failed", async () => {
      const others = fake.overrides.local;
      let isDown = true;
      fake.overrides.local = (body) => {
        if (isDown && body.thread_ids) throw new Error("disk full");
        return others?.(body);
      };
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      await settle();
      answer({ type: "ack" });
      expect(await joining).toBe(true);
      expect(await leaving).toBe(false);
      expect(groups.pendingGroupWrites()).toEqual([
        {
          kind: "ungroup",
          machine: store.getState().focus,
          groupId: "g1",
          joinedBefore: T2,
          members: [{ threadId: "t_new", joinedBefore: T3 }],
        },
      ]);
      isDown = false;
      later(16_000);
      runSync();
      await settle();
      await settle();
      expect(sent("local", "ungroup_threads").at(-1)).toEqual({
        type: "ungroup_threads",
        group_id: "g1",
        joined_before: T3,
        thread_ids: ["t_new"],
      });
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("keeps the one that was joining for the retry, also when nothing got through at all", async () => {
      const others = fake.overrides.local;
      let isDown = true;
      fake.overrides.local = (body) => {
        if (isDown && body.type === "ungroup_threads") throw new Error("disk full");
        return others?.(body);
      };
      const pressed = Date.now();
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      await settle();
      answer({ type: "ack" });
      expect(await joining).toBe(true);
      expect(await leaving).toBe(false);
      // Its row has not come and nobody could ask when it joined: by now, it had.
      expect(sent("local", "get_thread")).toEqual([]);
      isDown = false;
      later(16_000);
      runSync();
      await settle();
      await settle();
      const last = sent("local", "ungroup_threads").at(-1);
      expect(last).toMatchObject({ group_id: "g1", thread_ids: ["t_new"] });
      const by = Date.parse(String(last?.joined_before)) - pressed;
      expect(by).toBeGreaterThanOrEqual(0);
      expect(by).toBeLessThan(16_000);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("leaves a thread in the group another device moved it to meanwhile", async () => {
      there = { group: { id: "g2", name: "Gamma", named_at: T0, joined_at: T3 } };
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      await settle();
      answer({ type: "ack" });
      await Promise.all([joining, leaving]);
      expect(ungroups()).toEqual([T2]);
      // Nothing that takes it out of whichever group it is in.
      expect(sent("local", "set_thread_group").map((body) => body.group)).toEqual([beta]);
    });

    it("asks nothing more once the thread's own row says when it joined", async () => {
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      await settle();
      store.upsertThreadOn(store.getState().focus, thread("t_new", "host_desk", member(T3)));
      answer({ type: "ack" });
      await Promise.all([joining, leaving]);
      expect(sent("local", "get_thread")).toEqual([]);
      expect(ungroups()).toEqual([T2, T3]);
    });

    it("leaves a thread alone whose join was refused", async () => {
      const joining = groups.setThreadsGroup(["t_new"], beta);
      const leaving = groups.ungroupThreadGroup(group());
      answer(Promise.reject(new Error("no such group")));
      expect(await joining).toBe(false);
      await leaving;
      expect(sent("local", "set_thread_group")).toHaveLength(1);
    });
  });

  it("says that a change may not have arrived when only its answer was lost", async () => {
    // From the modules this window runs: `instanceof` tells a lost answer.
    const { clientProto, ReinRequestError } = await import("@/lib/client/errors");
    let error: Error = new ReinRequestError(clientProto("internal", "closed"));
    fake.overrides.local = (body) => {
      if (body.type.startsWith("list_")) return undefined;
      throw error;
    };
    const said = async (act: () => Promise<boolean>) => {
      fake.toasts.length = 0;
      expect(await act()).toBe(false);
      return fake.toasts.map((toast) => toast.title);
    };
    const leave = () => groups.setThreadsGroup(["t_desk"], null);
    const rename = () => groups.renameThreadGroup(group(), "Launch");
    const lost = error;
    // Leaving last: a thread that may have left shows outside the group for a moment.
    for (const [act, failed] of [
      [rename, "Couldn’t rename the group"],
      [leave, "Couldn’t take the thread out of its group"],
    ] as const) {
      error = lost;
      expect(await said(act)).toEqual([expect.stringContaining("may not have reached")]);
      error = new Error("disk full");
      expect(await said(act)).toEqual([failed]);
    }
  });

  it("takes a thread out of a group after putting it in, when that is the order pressed", async () => {
    store.upsertThreadOn(store.getState().focus, thread("t_a", "host_desk"));
    store.upsertThreadOn(store.getState().focus, thread("t_b", "host_desk"));
    let answer: (value: unknown) => void = () => undefined;
    fake.overrides.local = (body) =>
      body.type === "get_thread"
        ? {
            type: "thread",
            summary: thread("t_b", "host_desk", member(T1)),
            events: [],
            next_seq: 1,
          }
        : body.type === "set_thread_group" && body.thread_id === "t_a"
          ? new Promise((resolve) => {
              answer = resolve;
            })
          : undefined;
    const joining = groups.setThreadsGroup(["t_a", "t_b"], {
      id: "g1",
      name: "Beta",
      named_at: T0,
    });
    const leaving = groups.setThreadsGroup(["t_b"], null);
    await settle();
    expect(sent("local", "set_thread_group")).toHaveLength(1);
    answer({ type: "ack" });
    await Promise.all([joining, leaving]);
    const forB = clientNamed("local").requests.filter(
      (body) =>
        body.thread_id === "t_b" || (body.thread_ids as string[] | undefined)?.includes("t_b"),
    );
    expect(forB.map((body) => body.type)).toEqual([
      "set_thread_group",
      "get_thread",
      "ungroup_threads",
    ]);
  });

  describe("taking one thread out of its group", () => {
    const elsewhere = { group: { id: "g2", name: "Gamma", named_at: T0, joined_at: T1 } };
    const removals = () =>
      clientNamed("local").requests.filter(
        (body) =>
          body.type === "ungroup_threads" ||
          (body.type === "set_thread_group" && body.group === null),
      );

    it("names the group it showed and its own join, so no other group loses it", async () => {
      expect(await groups.setThreadsGroup(["t_desk"], null)).toBe(true);
      expect(removals()).toEqual([
        { type: "ungroup_threads", group_id: "g1", joined_before: T2, thread_ids: ["t_desk"] },
      ]);
    });

    /** What the desktop itself says of its thread, whatever its row here still shows. */
    const reallyIn = (group: Partial<ThreadSummary>) => {
      fake.overrides.local = (body) =>
        body.type === "get_thread"
          ? {
              type: "thread",
              summary: thread("t_desk", "host_desk", group),
              events: [],
              next_seq: 1,
            }
          : undefined;
    };

    it("believes an older daemon's thread and not its row, which may come late", async () => {
      store.patchMachine(store.getState().focus, () => ({ ungroupMembers: false }));
      reallyIn(elsewhere);
      expect(await groups.setThreadsGroup(["t_desk"], null)).toBe(true);
      expect(removals()).toEqual([]);
    });

    it.each([
      ["taken out by itself", () => groups.setThreadsGroup(["t_desk"], null), [T3]],
      ["ungrouped with the rest", () => groups.ungroupThreadGroup(group()), [T2, T3]],
    ])(
      "goes by the later join of one that came back to its group, %s",
      async (_what, act, times) => {
        reallyIn(member(T3));
        const named = (id: string) => ({ id, name: id === "g1" ? "Beta" : "Gamma", named_at: T0 });
        // Out and back in, and its computer has sent no row since.
        const moves = ["g2", "g1"].map((id) => groups.setThreadsGroup(["t_desk"], named(id)));
        const leaving = act();
        await Promise.all([...moves, leaving]);
        expect(sent("local", "ungroup_threads").map((body) => body.joined_before)).toEqual(times);
        expect(sent("local", "ungroup_threads").at(-1)?.thread_ids).toEqual(["t_desk"]);
      },
    );

    it("looks right before it asks an older daemon, which cannot be told the group", async () => {
      const front = store.getState().focus;
      store.patchMachine(front, () => ({ ungroupMembers: false }));
      let pinned: (value: unknown) => void = () => undefined;
      fake.overrides.local = (body) => {
        if (body.type === "get_thread") {
          const summary = thread("t_desk", "host_desk", elsewhere);
          return { type: "thread", summary, events: [], next_seq: 1 };
        }
        return body.type === "pin_thread"
          ? new Promise((resolve) => {
              pinned = resolve;
            })
          : undefined;
      };
      const pinning = store.pinThread("t_desk");
      const leaving = groups.setThreadsGroup(["t_desk"], null);
      // It waits behind the pin, and another device moves the thread.
      store.upsertThreadOn(front, thread("t_desk", "host_desk", elsewhere));
      pinned({ type: "ack" });
      await Promise.all([pinning, leaving]);
      expect(removals()).toEqual([]);
      expect(groups.groupOfRow("t_desk")).toBe("g2");
      // A second move could happen after the read, before an unconditional removal.
      expect(await groups.setThreadsGroup(["t_desk"], null)).toBe(false);
      expect(removals()).toEqual([]);
      expect(groups.groupOfRow("t_desk")).toBe("g2");
      expect(fake.toasts.at(-1)?.description).toContain("Update rein");
    });

    it("leaves it in the group it had when the join before it was refused", async () => {
      store.upsertThreadOn(store.getState().focus, thread("t_gamma", "host_desk", elsewhere));
      fake.overrides.local = (body) => {
        if (body.type === "set_thread_group") throw new Error("no such group");
        if (body.type !== "get_thread") return undefined;
        const summary = thread("t_gamma", "host_desk", elsewhere);
        return { type: "thread", summary, events: [], next_seq: 1 };
      };
      const joining = groups.setThreadsGroup(["t_gamma"], { id: "g1", name: "Beta", named_at: T0 });
      const leaving = groups.setThreadsGroup(["t_gamma"], null);
      expect(await joining).toBe(false);
      expect(await leaving).toBe(true);
      expect(removals()).toEqual([]);
    });
  });

  it("never retries a group's failed pin over an unpin pressed after it", async () => {
    let refuse: (error: Error) => void = () => undefined;
    fake.overrides.local = (body) =>
      body.type === "pin_thread"
        ? new Promise((_resolve, reject) => {
            refuse = reject;
          })
        : undefined;
    const pinning = groups.pinThreadGroup(group(), group().members, true);
    await settle();
    // Pressed a moment later than the group's pin.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(Date.now() + 5);
    const unpinning = store.unpinThread("t_desk");
    refuse(new Error("disk full"));
    expect(await unpinning).toBe(true);
    expect(await pinning).toBe(false);
    expect(sent("local", "unpin_thread")).toHaveLength(1);
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  it("lets go of a waiting pin once its thread was settled by hand, even before the sync runs", async () => {
    setStatus("laptop", "offline");
    await groups.pinThreadGroup(group(), group().members, true);
    expect(groups.pendingGroupWrites()).toHaveLength(1);
    // The laptop is back, still listing its member unpinned in the group, and
    // the person settles it. The waiting pin would open it again.
    later();
    await laptopBack();
    expect(await store.settleThread(`t_lap@@${LAPTOP}`)).toBe(true);
    runSync();
    await settle();
    expect(pinsTo("laptop")).toEqual([]);
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  describe("an ungroup the laptop missed", () => {
    beforeEach(async () => {
      setStatus("laptop", "offline");
      expect(await groups.ungroupThreadGroup(group())).toBe(true);
      // The desktop's members leave now, up to the newest join it listed.
      expect(sent("local", "ungroup_threads")).toEqual([
        { type: "ungroup_threads", group_id: "g1", joined_before: T2 },
      ]);
      expect(sent("laptop", "ungroup_threads")).toEqual([]);
      expect(groups.pendingGroupWrites()).toEqual([
        { kind: "ungroup", machine: LAPTOP, groupId: "g1", joinedBefore: T1 },
      ]);
    });

    it("is sent with its cutoff after a cold reconnect with an empty list, and kept until answered", async () => {
      let answer: (value: unknown) => void = () => undefined;
      fake.overrides.laptop = (body) =>
        body.type === "ungroup_threads"
          ? new Promise((resolve) => {
              answer = resolve;
            })
          : undefined;
      fake.lists.laptop = [];
      await laptopBack();
      groups.syncThreadGroups();
      await settle();
      // The daemon checks the cutoff against each member under its lock.
      expect(sent("laptop", "ungroup_threads")).toEqual([
        { type: "ungroup_threads", group_id: "g1", joined_before: T1 },
      ]);
      expect(groups.pendingGroupWrites()).toHaveLength(1);
      await act(async () => {
        answer({ type: "thread_group_changed", threads: 1 });
      });
      await settle();
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("survives a failed first request and is sent again", async () => {
      let fail = true;
      fake.overrides.laptop = (body) => {
        if (body.type !== "ungroup_threads") return undefined;
        if (fail) throw new Error("timed out");
        return { type: "thread_group_changed", threads: 1 };
      };
      await laptopBack();
      groups.syncThreadGroups();
      await settle();
      expect(sent("laptop", "ungroup_threads")).toHaveLength(1);
      expect(groups.pendingGroupWrites()).toHaveLength(1);

      fail = false;
      vi.useFakeTimers({ toFake: ["Date"] });
      vi.setSystemTime(Date.now() + 60_000);
      groups.syncThreadGroups();
      await settle();
      expect(sent("laptop", "ungroup_threads")).toHaveLength(2);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });
  });

  it("pins on the online computer and on an offline one once it is back", async () => {
    setStatus("laptop", "offline");
    await groups.pinThreadGroup(group(), group().members, true);
    expect(sent("local", "pin_thread")).toEqual([
      expect.objectContaining({ type: "pin_thread", thread_id: "t_desk" }),
    ]);
    expect(sent("laptop", "pin_thread")).toEqual([]);
    expect(groups.pendingGroupWrites()).toEqual([
      { kind: "pin", machine: LAPTOP, groupId: "g1", threadId: "t_lap", pin: true },
    ]);

    await laptopBack();
    groups.syncThreadGroups();
    await settle();
    // The daemon pins it only while it is still in the group.
    expect(sent("laptop", "pin_group_member")).toEqual([
      { type: "pin_group_member", thread_id: "t_lap", group_id: "g1", pinned: true },
    ]);
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  it("drops a pending pin whose thread left the group meanwhile, sending nothing", async () => {
    setStatus("laptop", "offline");
    await groups.pinThreadGroup(group(), group().members, true);
    fake.lists.laptop = [thread("t_lap", "host_laptop")];
    await laptopBack();
    groups.syncThreadGroups();
    await settle();
    expect(sent("laptop", "pin_thread")).toEqual([]);
    expect(groups.pendingGroupWrites()).toEqual([]);
  });

  describe("with the app's sync running", () => {
    for (const pin of [true, false]) {
      it(`waits for the reconnected laptop's own list before a pending ${pin ? "pin" : "unpin"}`, async () => {
        runSync();
        // The laptop lists its member in the group, pinned for an unpin.
        fake.lists.laptop = [thread("t_lap", "host_laptop", { ...member(T1), pinned: !pin })];
        later();
        await laptopBack();
        setStatus("laptop", "offline");
        await groups.pinThreadGroup(group(), group().members, pin);
        expect(groups.pendingGroupWrites()).toEqual([
          { kind: "pin", machine: LAPTOP, groupId: "g1", threadId: "t_lap", pin },
        ]);
        // Meanwhile, on another device, the laptop's thread left the group.
        fake.lists.laptop = [thread("t_lap", "host_laptop", { pinned: !pin })];
        later();
        await laptopBack();
        await settle();
        // The rows the laptop had before it went offline said "in the group";
        // its new list says otherwise, and nothing is sent.
        expect(pinsTo("laptop")).toEqual([]);
        expect(groups.pendingGroupWrites()).toEqual([]);
      });
    }

    it("sends a pending pin once the reconnected laptop listed it still in the group", async () => {
      runSync();
      setStatus("laptop", "offline");
      await groups.pinThreadGroup(group(), group().members, true);
      later();
      setStatus("laptop", "online");
      await settle();
      // Online, but its list is still the previous connection's.
      expect(pinsTo("laptop")).toEqual([]);
      for (const listener of clientNamed("laptop").handlers.ready) {
        listener(ready("host_laptop", "m_laptop"));
      }
      await settle();
      await settle();
      expect(pinsTo("laptop")).toEqual([
        { type: "pin_group_member", thread_id: "t_lap", group_id: "g1", pinned: true },
      ]);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("tries a failed write again on a timer, with nothing else changing, until sync stops", async () => {
      later();
      runSync();
      let fail = true;
      fake.overrides.laptop = (body) => {
        if (body.type !== "ungroup_threads") return undefined;
        if (fail) throw new Error("timed out");
        return { type: "thread_group_changed", threads: 1 };
      };
      expect(await groups.ungroupThreadGroup(group())).toBe(false);
      expect(sent("laptop", "ungroup_threads")).toHaveLength(1);
      expect(groups.pendingGroupWrites()).toHaveLength(1);

      // Still failing: the timer tries again, and again later.
      await vi.advanceTimersByTimeAsync(15_000);
      await settle();
      expect(sent("laptop", "ungroup_threads")).toHaveLength(2);

      fail = false;
      await vi.advanceTimersByTimeAsync(15_000);
      await settle();
      expect(sent("laptop", "ungroup_threads")).toHaveLength(3);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("cancels the retry when sync stops", async () => {
      later();
      runSync();
      fake.overrides.laptop = (body) => {
        if (body.type === "rename_thread_group") throw new Error("timed out");
        return undefined;
      };
      expect(await groups.renameThreadGroup(group(), "Launch")).toBe(false);
      stopSync?.();
      stopSync = null;
      await vi.advanceTimersByTimeAsync(60_000);
      await settle();
      expect(sent("laptop", "rename_thread_group")).toHaveLength(1);
    });

    it("checks reachability when the retry fires: an offline laptop waits for its reconnect", async () => {
      later();
      runSync();
      fake.overrides.laptop = (body) => {
        if (body.type === "rename_thread_group") throw new Error("timed out");
        return undefined;
      };
      expect(await groups.renameThreadGroup(group(), "Launch")).toBe(false);
      setStatus("laptop", "offline");
      delete fake.overrides.laptop;
      await vi.advanceTimersByTimeAsync(15_000);
      await settle();
      expect(sent("laptop", "rename_thread_group")).toHaveLength(1);
      vi.setSystemTime(Date.now() + 1_000);
      await laptopBack();
      await settle();
      expect(sent("laptop", "rename_thread_group")).toHaveLength(2);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("keeps writes in memory when this device cannot save them, and says so once", async () => {
      runSync();
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
      });
      setStatus("laptop", "offline");
      expect(await groups.pinThreadGroup(group(), group().members, true)).toBe(true);
      await groups.renameThreadGroup(group(), "Launch");
      expect(groups.pendingGroupWrites()).toEqual([
        expect.objectContaining({ kind: "pin", machine: LAPTOP, threadId: "t_lap" }),
        expect.objectContaining({ kind: "rename", machine: LAPTOP }),
      ]);
      const warned = fake.toasts.filter(
        (toast) =>
          toast.title === "Group changes for offline computers can’t be saved on this device",
      );
      expect(warned).toHaveLength(1);

      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([
        { type: "pin_group_member", thread_id: "t_lap", group_id: "g1", pinned: true },
      ]);
      expect(sent("laptop", "rename_thread_group")).toHaveLength(1);
      expect(groups.pendingGroupWrites()).toEqual([]);
    });
  });

  it("pins each row on its own computer when the computer in front changes mid-way", async () => {
    let answer: (value: unknown) => void = () => undefined;
    let held = false;
    // The laptop's first pin waits; any later one answers at once.
    fake.overrides.laptop = (body) => {
      if (body.type !== "pin_thread" || held) return undefined;
      held = true;
      return new Promise((resolve) => {
        answer = resolve;
      });
    };
    // The laptop's member is first; the desktop's id is a plain one while it is in front.
    expect(group().members.map((row) => row.thread_id)).toEqual([
      expect.stringContaining("t_lap@@"),
      "t_desk",
    ]);
    const pinning = groups.pinThreadGroup(group(), group().members, true);
    await settle();
    store.focusMachine(LAPTOP);
    await settle();
    expect(store.getState().focus).toBe(LAPTOP);
    await act(async () => {
      answer({ type: "ok" });
    });
    expect(await pinning).toBe(true);
    expect(sent("laptop", "pin_thread").map((body) => body.thread_id)).toEqual(["t_lap"]);
    expect(sent("local", "pin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
  });

  it("offers one Undo for Unpin group, and Undo pins every thread back", async () => {
    const undo = await import("@/lib/threadUndo");
    const shown: Array<{ action: string; count: number } | null> = [];
    undo.setUndoNoticeView({ show: (notice) => shown.push(notice), undone: () => undefined });
    const pinned = group().members.map((row) => ({ ...row, pinned: true }));
    expect(await groups.pinThreadGroup(group(), pinned, false)).toBe(true);
    expect(sent("laptop", "unpin_thread")).toHaveLength(1);
    expect(sent("local", "unpin_thread")).toHaveLength(1);
    expect(shown).toEqual([{ action: "unpinned", count: 2 }]);

    expect(undo.undoLatestThreadAction()).toBe(true);
    await settle();
    expect(sent("laptop", "pin_thread").map((body) => body.thread_id)).toEqual(["t_lap"]);
    expect(sent("local", "pin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
  });

  it("leaves Ctrl+Z to words typed before an unpin of the group failed", async () => {
    const undo = await import("@/lib/threadUndo");
    let refuse: (error: Error) => void = () => undefined;
    fake.overrides.local = (body) =>
      body.type === "unpin_thread"
        ? new Promise((_resolve, reject) => {
            refuse = reject;
          })
        : undefined;
    const pinned = group()
      .members.filter((row) => row.title === "t_desk")
      .map((row) => ({ ...row, pinned: true }));
    const unpinning = groups.pinThreadGroup(group(), pinned, false);
    await settle();
    undo.releaseUndoShortcut();
    refuse(new Error("disk full"));
    expect(await unpinning).toBe(false);
    // Kept for another try, and its Undo is offered, but not by that key.
    expect(undo.currentUndoNotice()).toEqual({ action: "unpinned", count: 1 });
    expect(undo.undoClaimsShortcut()).toBe(false);
    undo.resetThreadUndo();
  });

  it("leaves another computer's switch alone when a settings save answers after a focus change", async () => {
    // The desktop has groups off; the laptop has them on.
    for (const listener of clientNamed("local").handlers.groups) listener(false);
    await settle();
    expect(store.getState().threadGroups).toBe(false);
    let answer: (value: unknown) => void = () => undefined;
    fake.overrides.local = (body) => {
      if (body.type === "get_thread_lifecycle_settings") {
        return {
          type: "thread_lifecycle_settings",
          settings: { auto_settle_after_days: 3, settle_on_merge: true, keep_pull_requests: false },
        };
      }
      if (body.type === "set_thread_lifecycle_settings") {
        return new Promise((resolve) => {
          answer = resolve;
        });
      }
      return undefined;
    };
    const { loadLifecycleSettings, saveLifecycleSettings } = await import("./lifecycleSettings");
    await loadLifecycleSettings();
    const saving = saveLifecycleSettings({ auto_settle_after_days: 5 });
    await settle();
    store.focusMachine(LAPTOP);
    await settle();
    expect(store.getState().threadGroups).toBe(true);
    await act(async () => {
      answer({
        type: "thread_lifecycle_settings",
        settings: {
          auto_settle_after_days: 5,
          settle_on_merge: true,
          keep_pull_requests: false,
          thread_groups: false,
        },
      });
    });
    expect(await saving).toBe(true);
    // The desktop's "off" never lands on the laptop now in front.
    expect(store.getState().threadGroups).toBe(true);
    expect(groups.groupsOnMachine(LAPTOP)).toBe(true);
  });

  it("asks once before Unpin group, and Cancel sends nothing", async () => {
    // The dialog's own loader waits for these texts.
    const { ensureNamespaces } = await import("@/lib/i18n");
    await ensureNamespaces(["dialogs"]);
    const { setConfirmUnpin } = await import("./settings");
    const { ThreadGroupDialogs } = await import("./ThreadGroupDialogs");
    setConfirmUnpin(true);
    render(createElement(ThreadGroupDialogs));
    act(() => groups.requestUnpinGroup(group()));
    expect(await screen.findByRole("alertdialog")).toBeTruthy();
    expect(screen.getByText("Unpin “Beta”?")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await settle();
    expect(sent("local", "unpin_thread")).toEqual([]);
    expect(sent("laptop", "unpin_thread")).toEqual([]);
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it("closes its own dialog when a save comes through, and none opened since", async () => {
    const { ensureNamespaces } = await import("@/lib/i18n");
    await ensureNamespaces(["dialogs"]);
    const dialogs = await import("./groupDialogs");
    const { ThreadGroupDialogs } = await import("./ThreadGroupDialogs");
    let answers: Array<() => void> = [];
    fake.overrides.local = (body) =>
      body.type === "rename_thread_group"
        ? new Promise((resolve) => {
            answers.push(() => resolve({ type: "thread_group_changed", threads: 1 }));
          })
        : undefined;
    const answer = () =>
      act(async () => {
        // The laptop is asked first; the desktop's turn comes after its answer.
        await settle();
        for (const each of answers) each();
        answers = [];
        await settle();
        await settle();
      });
    render(createElement(ThreadGroupDialogs));
    const rename = async (name: string) => {
      act(() => dialogs.openGroupRename("g1"));
      fireEvent.change(await screen.findByLabelText("Name"), { target: { value: name } });
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Rename" }));
      });
    };
    await rename("Launch");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    act(() => dialogs.openGroupAssign(["t_desk"]));
    const field = await screen.findByLabelText<HTMLInputElement>("Group name");
    fireEvent.change(field, { target: { value: "Half a na" } });
    await answer();
    expect(screen.getByLabelText<HTMLInputElement>("Group name").value).toBe("Half a na");
    act(() => dialogs.closeGroupDialog());
    // Left open, the same save closes it.
    await rename("Landing");
    await answer();
    expect(screen.queryByLabelText("Name")).toBeNull();
  });

  it("turns Thread groups on for the computer in front only, sending nothing else", async () => {
    // Each computer has its own rules; the desktop's were read first.
    fake.overrides.local = (body) =>
      body.type === "get_thread_lifecycle_settings"
        ? {
            type: "thread_lifecycle_settings",
            settings: {
              auto_settle_after_days: 3,
              settle_on_merge: true,
              keep_pull_requests: false,
            },
          }
        : undefined;
    fake.overrides.laptop = (body) =>
      body.type === "set_thread_groups_enabled"
        ? {
            type: "thread_lifecycle_settings",
            settings: {
              auto_settle_after_days: 30,
              settle_on_merge: false,
              keep_pull_requests: true,
              thread_groups: false,
            },
          }
        : undefined;
    const { loadLifecycleSettings } = await import("./lifecycleSettings");
    await loadLifecycleSettings();
    store.focusMachine(LAPTOP);
    await settle();
    expect(store.getState().focus).toBe(LAPTOP);

    expect(await groups.setThreadGroupsOn(false)).toBe(true);
    expect(sent("laptop", "set_thread_groups_enabled")).toEqual([
      { type: "set_thread_groups_enabled", enabled: false },
    ]);
    // No lifecycle settings went anywhere: the desktop's rules stay on the desktop.
    expect(sent("laptop", "set_thread_lifecycle_settings")).toEqual([]);
    expect(sent("local", "set_thread_lifecycle_settings")).toEqual([]);
    expect(sent("local", "set_thread_groups_enabled")).toEqual([]);
    expect(store.getState().threadGroups).toBe(false);
    expect(store.getState().elsewhere.local?.threadGroups).toBe(true);
  });

  describe("Unpin group", () => {
    /** Both members pinned; the laptop's is snoozed, so it lists under Snoozed, not Pinned. */
    function pinBoth(): void {
      store.upsertThreadOn(
        store.getState().focus,
        thread("t_desk", "host_desk", { ...member(T2), pinned: true, section: "pinned" }),
      );
      const until = new Date(Date.now() + 3_600_000).toISOString();
      store.upsertThreadOn(
        LAPTOP,
        thread("t_lap", "host_laptop", {
          ...member(T1),
          pinned: true,
          snoozed_until: until,
          section: "snoozed",
        }),
      );
    }

    async function noticeRecorder() {
      const undo = await import("@/lib/threadUndo");
      const shown: Array<{ action: string; count: number } | null> = [];
      undo.setUndoNoticeView({ show: (notice) => shown.push(notice), undone: () => undefined });
      return { undo, shown };
    }

    it("unpins every pinned member, a snoozed one too, with no confirmation", async () => {
      pinBoth();
      groups.requestUnpinGroup(group());
      await settle();
      await settle();
      expect(sent("local", "unpin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
      expect(sent("laptop", "unpin_thread").map((body) => body.thread_id)).toEqual(["t_lap"]);
    });

    it("unpins the same members once confirmed", async () => {
      const { setConfirmUnpin } = await import("./settings");
      const { ThreadGroupDialogs } = await import("./ThreadGroupDialogs");
      setConfirmUnpin(true);
      pinBoth();
      render(createElement(ThreadGroupDialogs));
      act(() => groups.requestUnpinGroup(group()));
      expect(await screen.findByRole("alertdialog")).toBeTruthy();
      expect(sent("local", "unpin_thread")).toEqual([]);
      fireEvent.click(screen.getByRole("button", { name: "Unpin group" }));
      await settle();
      await settle();
      expect(sent("local", "unpin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
      expect(sent("laptop", "unpin_thread").map((body) => body.thread_id)).toEqual(["t_lap"]);
    });

    it("offers one Undo with a sleeping laptop, and Undo means the laptop never receives the unpin", async () => {
      runSync();
      const { undo, shown } = await noticeRecorder();
      pinBoth();
      setStatus("laptop", "offline");
      await groups.unpinThreadGroup(group());
      expect(sent("local", "unpin_thread")).toHaveLength(1);
      expect(shown.at(-1)).toEqual({ action: "unpinned", count: 2 });

      expect(undo.undoLatestThreadAction()).toBe(true);
      await settle();
      expect(sent("local", "pin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
      expect(groups.pendingGroupWrites()).toEqual([]);

      // The laptop wakes up still listing its member pinned in the group.
      fake.lists.laptop = [thread("t_lap", "host_laptop", { ...member(T1), pinned: true })];
      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([]);
    });

    it("offers Undo when every member's computer is offline", async () => {
      const { undo, shown } = await noticeRecorder();
      pinBoth();
      setStatus("local", "offline");
      setStatus("laptop", "offline");
      await groups.unpinThreadGroup(group());
      expect(groups.pendingGroupWrites()).toHaveLength(2);
      expect(shown.at(-1)).toEqual({ action: "unpinned", count: 2 });
      expect(undo.undoLatestThreadAction()).toBe(true);
      await settle();
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("pins a member back after Undo when its unpin already reached its computer", async () => {
      runSync();
      const { undo } = await noticeRecorder();
      pinBoth();
      setStatus("laptop", "offline");
      await groups.unpinThreadGroup(group());
      // The laptop comes back and takes the unpin before Undo is pressed.
      fake.lists.laptop = [thread("t_lap", "host_laptop", { ...member(T1), pinned: true })];
      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([
        { type: "pin_group_member", thread_id: "t_lap", group_id: "g1", pinned: false },
      ]);
      store.upsertThreadOn(LAPTOP, thread("t_lap", "host_laptop", { ...member(T1) }));
      expect(undo.undoLatestThreadAction()).toBe(true);
      await settle();
      await settle();
      expect(pinsTo("laptop").at(-1)).toEqual({
        type: "pin_group_member",
        thread_id: "t_lap",
        group_id: "g1",
        pinned: true,
      });
    });

    it("cancels an unsent pin when the group is unpinned before the laptop is back", async () => {
      runSync();
      setStatus("laptop", "offline");
      await groups.pinThreadGroup(group(), group().members, true);
      expect(groups.pendingGroupWrites()).toEqual([
        expect.objectContaining({ kind: "pin", machine: LAPTOP, threadId: "t_lap", pin: true }),
      ]);
      // The desktop took its pin; the laptop's row still lists unpinned.
      store.upsertThreadOn(
        store.getState().focus,
        thread("t_desk", "host_desk", { ...member(T2), pinned: true, section: "pinned" }),
      );
      expect(groups.pinnedMembers(group()).map((row) => row.title)).toEqual(["t_lap", "t_desk"]);
      await groups.unpinThreadGroup(group());
      expect(sent("local", "unpin_thread").map((body) => body.thread_id)).toEqual(["t_desk"]);
      expect(groups.pendingGroupWrites()).toEqual([]);

      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([]);
    });

    it("pins the laptop's member back when Undo comes while its replayed unpin awaits a reply", async () => {
      runSync();
      const { undo } = await noticeRecorder();
      pinBoth();
      setStatus("laptop", "offline");
      await groups.unpinThreadGroup(group());
      let answer: (value: unknown) => void = () => undefined;
      fake.overrides.laptop = (body) =>
        body.type === "pin_group_member" && body.pinned === false
          ? new Promise((resolve) => {
              answer = resolve;
            })
          : undefined;
      // The laptop comes back still listing its member pinned; the unpin goes and waits.
      fake.lists.laptop = [thread("t_lap", "host_laptop", { ...member(T1), pinned: true })];
      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([
        { type: "pin_group_member", thread_id: "t_lap", group_id: "g1", pinned: false },
      ]);

      expect(undo.undoLatestThreadAction()).toBe(true);
      await settle();
      // Nothing goes beside the unpin on its way.
      expect(pinsTo("laptop")).toHaveLength(1);

      // The reply comes before the row does: the row still lists pinned.
      await act(async () => {
        answer({ type: "ok" });
      });
      await settle();
      await settle();
      expect(pinsTo("laptop").at(-1)).toEqual({
        type: "pin_group_member",
        thread_id: "t_lap",
        group_id: "g1",
        pinned: true,
      });
      expect(groups.pendingGroupWrites()).toEqual([]);
    });

    it("cancels an unsent unpin when the group is pinned again from the other section", async () => {
      runSync();
      pinBoth();
      setStatus("laptop", "offline");
      await groups.unpinThreadGroup(group());
      store.upsertThreadOn(
        store.getState().focus,
        thread("t_desk", "host_desk", { ...member(T2), pinned: false }),
      );
      // Pin group from the desktop's block, which shows only the desktop's row.
      const desk = group().members.filter((row) => row.title === "t_desk");
      await groups.pinThreadGroup(group(), desk, true);
      expect(groups.pendingGroupWrites()).toEqual([]);
      later();
      await laptopBack();
      await settle();
      expect(pinsTo("laptop")).toEqual([]);
    });

    describe("Pin group with nothing queued", () => {
      /** One member in each section: the laptop's active, the desktop's snoozed and settled. */
      function oneInEachSection(): Record<"active" | "snoozed" | "settled", ThreadSummary> {
        const until = new Date(Date.now() + 3_600_000).toISOString();
        store.upsertThreadOn(
          store.getState().focus,
          thread("t_desk", "host_desk", {
            ...member(T2),
            snoozed_until: until,
            section: "snoozed",
          }),
        );
        store.upsertThreadOn(
          store.getState().focus,
          thread("t_done", "host_desk", {
            ...member(T2),
            section: "settled",
            settled_at: T2,
          }),
        );
        const byTitle = (title: string) => {
          const row = group().members.find((candidate) => candidate.title === title);
          if (!row) throw new Error(`no member ${title}`);
          return row;
        };
        return { active: byTitle("t_lap"), snoozed: byTitle("t_desk"), settled: byTitle("t_done") };
      }

      for (const [section, threadId, machine] of [
        ["active", "t_lap", "laptop"],
        ["snoozed", "t_desk", "local"],
        ["settled", "t_done", "local"],
      ] as const) {
        it(`pins only the ${section} heading's own row`, async () => {
          const rows = oneInEachSection();
          expect(groups.pendingGroupWrites()).toEqual([]);
          expect(await groups.pinThreadGroup(group(), [rows[section]], true)).toBe(true);
          // Pinning wakes a snoozed thread and reopens a settled one, so no
          // other member is touched.
          const all = [...pinsTo("local"), ...pinsTo("laptop")];
          expect(all.map((body) => body.thread_id)).toEqual([threadId]);
          expect(pinsTo(machine)).toEqual([
            expect.objectContaining({ type: "pin_thread", thread_id: threadId }),
          ]);
          expect(groups.pendingGroupWrites()).toEqual([]);
        });
      }
    });

    it("stops counting a member in the Undo once it is pinned again from its own row", async () => {
      const { undo } = await noticeRecorder();
      pinBoth();
      await groups.unpinThreadGroup(group());
      expect(undo.currentUndoNotice()).toEqual({ action: "unpinned", count: 2 });
      // The desktop's row names its thread by the plain id.
      await store.pinThread("t_desk");
      expect(undo.currentUndoNotice()).toEqual({ action: "unpinned", count: 1 });
    });
  });

  describe("New thread in group, moved to another computer", () => {
    /** Both members are chats, so the draft can start on either computer. */
    async function chatDraft() {
      store.upsertThreadOn(
        store.getState().focus,
        thread("t_desk", "host_desk", { ...member(T2), chat: true }),
      );
      store.upsertThreadOn(LAPTOP, thread("t_lap", "host_laptop", { ...member(T1), chat: true }));
      expect(groups.startThreadInGroup(group())).toBe(true);
      await settle();
      const preset = store.getState().ui.newThreadPreset;
      expect(preset).toMatchObject({ chat: true, group: { id: "g1" } });
      expect(preset?.machine).not.toBe(LAPTOP);
      const { DraftMachineChip } = await import("@/features/newThread/DraftMachineChip");
      render(
        createElement(DraftMachineChip, {
          preset,
          draft: { text: "Plan the launch" },
          fallback: null,
        }),
      );
      return preset;
    }

    async function pickLaptop(): Promise<void> {
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Laptop" }));
      });
      await settle();
    }

    it("keeps the group when the draft moves to a computer that lists groups", async () => {
      await chatDraft();
      await pickLaptop();
      const moved = store.getState().ui.newThreadPreset;
      expect(moved).toMatchObject({ machine: LAPTOP, carry: { text: "Plan the launch" } });
      expect(moved?.group?.id).toBe("g1");
      expect(groups.draftGroupOf(moved)?.id).toBe("g1");
    });

    it("keeps the person's choice to start outside the group", async () => {
      const preset = await chatDraft();
      if (preset) groups.dropDraftGroup(preset);
      await pickLaptop();
      const moved = store.getState().ui.newThreadPreset;
      expect(moved?.machine).toBe(LAPTOP);
      expect(groups.draftGroupOf(moved)).toBeNull();
    });

    it("leaves the group behind on a computer with groups off, and joins again on the way back", async () => {
      for (const listener of clientNamed("laptop").handlers.groups) listener(false);
      await settle();
      const preset = await chatDraft();
      await pickLaptop();
      const moved = store.getState().ui.newThreadPreset;
      expect(moved?.machine).toBe(LAPTOP);
      expect(moved?.group).toBeUndefined();
      expect(moved?.groupSkipped?.id).toBe("g1");
      expect(groups.draftGroupTo(preset?.machine as string)).toEqual({
        group: expect.objectContaining({ id: "g1" }),
      });
    });
  });

  describe("New thread in group, then Add project… from its draft", () => {
    const added = {
      id: "p_new",
      host: "host_desk",
      path: "/home/desk/new",
      name: "new",
      created_at: "2026-12-14T08:00:00Z",
      git: true,
    };

    /** A draft in g1 on the desktop, with its chooser open over it. */
    async function groupDraft(optOut: boolean) {
      store.upsertThreadOn(store.getState().focus, thread("t_desk", "host_desk", member(T2)));
      expect(groups.startThreadInGroup(group())).toBe(true);
      await settle();
      const preset = store.getState().ui.newThreadPreset;
      expect(preset).toMatchObject({ group: { id: "g1" } });
      if (optOut && preset) groups.dropDraftGroup(preset);
      return preset;
    }

    /** "Add project…" in the real chooser; the dialog adds a folder on the desktop and closes. */
    async function addThroughChooser(): Promise<void> {
      store.openNewThread();
      // The chooser is part of the lazy new-thread screen: load the screen's
      // own production namespace list, as its loader does.
      const [{ ensureNamespaces }, { PANE_NAMESPACES }] = await Promise.all([
        import("@/lib/i18n"),
        import("@/components/shell/lazyPanes"),
      ]);
      await ensureNamespaces(PANE_NAMESPACES.newThreadView);
      const { ProjectChooser } = await import("@/features/newThread/ProjectChooser");
      render(createElement(ProjectChooser));
      await act(async () => {
        fireEvent.click(screen.getByText("Add project…"));
      });
      await settle();
      const { markAdded } = await import("@/features/newThread/continueAfterAdd");
      markAdded(added as never, store.getState().focus);
      store.closeAddProject();
      await settle();
    }

    it("continues into the added project in the draft's group", async () => {
      await groupDraft(false);
      await addThroughChooser();
      const moved = store.getState().ui.newThreadPreset;
      expect(moved).toMatchObject({ host: "host_desk", workspace: "/home/desk/new" });
      expect(moved?.group?.id).toBe("g1");
      expect(groups.draftGroupOf(moved)?.id).toBe("g1");
    });

    it("keeps the person's choice to start outside the group", async () => {
      await groupDraft(true);
      await addThroughChooser();
      const moved = store.getState().ui.newThreadPreset;
      expect(moved).toMatchObject({ host: "host_desk", workspace: "/home/desk/new" });
      expect(groups.draftGroupOf(moved)).toBeNull();
    });

    it("reopens a draft parked under Add project still outside the group it was taken out of", async () => {
      await groupDraft(true);
      store.openAddProject();
      expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
      expect(store.getState().ui.newThreadOpen).toBe(false);
      store.closeAddProject();
      await settle();
      const back = store.getState().ui.newThreadPreset;
      expect(store.getState().ui.newThreadOpen).toBe(true);
      expect(back?.workspace).toBeDefined();
      expect(groups.draftGroupOf(back)).toBeNull();
    });

    it("reopens a parked draft in its group when the person left it in", async () => {
      await groupDraft(false);
      store.openAddProject();
      expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
      store.closeAddProject();
      await settle();
      expect(groups.draftGroupOf(store.getState().ui.newThreadPreset)?.id).toBe("g1");
    });
  });

  describe("Work on this PR (ADR-266)", () => {
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
      number: 7,
      headSha: "abc1234",
      title: "Fix the widget",
    } as const;
    const open = () =>
      store.openNewThread({
        host: "host_desk",
        workspace: "/home/desk/widget",
        carry: { text: "Look at it", pull },
      });

    it("goes along when the draft moves to another computer", async () => {
      open();
      groups.moveDraftTo(
        { machine: LAPTOP, host: "host_laptop", workspace: "/Users/lap/widget" },
        { carry: { text: "Look at it", pull } },
      );
      await settle();
      expect(store.getState().ui.newThreadPreset).toMatchObject({
        machine: LAPTOP,
        carry: { text: "Look at it", pull },
      });
    });

    it.each([
      ["taken over by the draft", true],
      ["never shown", false],
    ])("reopens a parked draft with what was %s in one place only", async (_what, taken) => {
      const { takeDraftSeed } = await import("./draftGroupDrop");
      open();
      const preset = store.getState().ui.newThreadPreset;
      if (taken && preset)
        expect(takeDraftSeed(preset)).toEqual({ carry: { text: "Look at it", pull } });
      store.openAddProject();
      expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
      store.closeAddProject();
      await settle();
      const back = store.getState().ui.newThreadPreset;
      expect(back?.workspace).toBe("/home/desk/widget");
      // The saved draft has it, or not any more: the target must not bring it back.
      if (taken) expect(back).not.toHaveProperty("carry");
      else expect(back?.carry?.pull).toEqual(pull);
      expect(back && "carry" in back).toBe(!taken);
    });
  });

  describe("with two windows open on this device", () => {
    it("keeps both windows' pending writes, and each window takes in the other's", async () => {
      const first = groups;
      setStatus("laptop", "offline");
      // A second window opens before either one queues anything.
      await boot();
      const second = groups;
      setStatus("laptop", "offline");

      await first.pinThreadGroup(first.groupById("g1") as never, [...group().members], true);
      await second.renameThreadGroup(second.groupById("g1") as never, "Launch");
      // Each window hears of the other's save.
      window.dispatchEvent(new StorageEvent("storage", { key: null }));
      for (const window of [first, second]) {
        expect(window.pendingGroupWrites()).toEqual([
          expect.objectContaining({ kind: "pin", machine: LAPTOP, threadId: "t_lap", pin: true }),
          expect.objectContaining({ kind: "rename", machine: LAPTOP }),
        ]);
      }

      // Both windows close; the app starts again.
      vi.resetModules();
      const reloaded = await import("./groups");
      expect(reloaded.pendingGroupWrites()).toEqual([
        expect.objectContaining({ kind: "pin", machine: LAPTOP, threadId: "t_lap" }),
        expect.objectContaining({ kind: "rename", machine: LAPTOP }),
      ]);
    });

    it("drops only what this window's computer answered, and the other window follows", async () => {
      const first = groups;
      setStatus("laptop", "offline");
      await first.renameThreadGroup(group(), "Launch");
      await boot();
      const second = groups;
      setStatus("laptop", "offline");
      await second.pinThreadGroup(group(), [...group().members], true);
      // The first window takes in the second's pin; the second read the rename when it opened.
      window.dispatchEvent(new StorageEvent("storage", { key: null }));
      expect(first.pendingGroupWrites()).toHaveLength(2);
      expect(second.pendingGroupWrites()).toHaveLength(2);

      // In the second window, the laptop comes back and takes both.
      runSync();
      later();
      await laptopBack();
      await settle();
      expect(second.pendingGroupWrites()).toEqual([]);
      window.dispatchEvent(new StorageEvent("storage", { key: null }));
      expect(first.pendingGroupWrites()).toEqual([]);
    });
  });

  it("lets go of a failed write's retry pause once a newer write took its place", async () => {
    fake.overrides.laptop = (body) =>
      body.type === "pin_thread" ? Promise.reject(new Error("busy")) : undefined;
    await groups.pinThreadGroup(group(), group().members, true);
    expect(groups.pendingGroupWrites()).toHaveLength(1);
    expect(groups.pendingRetries()).toBe(1);
    delete fake.overrides.laptop;
    await groups.pinThreadGroup(group(), group().members, true);
    expect(groups.pendingGroupWrites()).toEqual([]);
    expect(groups.pendingRetries()).toBe(0);
  });

  describe("a window capture waiting on the real chooser (ADR-154)", () => {
    const added = {
      id: "p_new",
      host: "host_desk",
      path: "/home/desk/new",
      name: "new",
      created_at: "2026-12-14T08:00:00Z",
      git: true,
    };

    /** The real chooser, open for a capture that found no draft; and its wait. */
    async function waitOnChooser() {
      const target = await import("@/features/capture/target");
      const [{ ensureNamespaces }, { PANE_NAMESPACES }] = await Promise.all([
        import("@/lib/i18n"),
        import("@/components/shell/lazyPanes"),
      ]);
      await ensureNamespaces(PANE_NAMESPACES.newThreadView);
      const { ProjectChooser } = await import("@/features/newThread/ProjectChooser");
      let result: Awaited<ReturnType<typeof target.waitForChosenDraft>> | null = null;
      const wait = target
        .waitForChosenDraft(() => store.openNewThread(), 60_000)
        .then((value) => {
          result = value;
          return value;
        });
      render(createElement(ProjectChooser));
      /** A slot for `selection`, once its draft can take files. */
      const slotFor = (trayKey: string, selection: object | null | undefined) =>
        target.registerCaptureSlot({
          trayKey,
          host: "host_desk",
          enabled: true,
          reason: null,
          selection: selection ?? null,
          ready: true,
        });
      return { target, wait, slotFor, result: () => result };
    }

    it("carries on through the real Add project… row into the new project's draft", async () => {
      const { target, wait, slotFor } = await waitOnChooser();
      await act(async () => {
        fireEvent.click(screen.getByText("Add project…"));
      });
      await settle();
      // The chooser closed and Add project opened, in separate updates.
      expect(store.getState().ui.newThreadChooserOpen).toBe(false);
      expect(store.getState().ui.addProjectOpen).toBe(true);
      const { markAdded } = await import("@/features/newThread/continueAfterAdd");
      markAdded(added as never, store.getState().focus);
      store.closeAddProject();
      await settle();
      const draft = store.getState().ui.newThreadPreset;
      expect(draft).toMatchObject({ host: "host_desk", workspace: "/home/desk/new" });
      slotFor("tray-new", draft);
      const result = await wait;
      expect("slot" in result && result.slot.trayKey).toBe("tray-new");
      target.resetCaptureSlots();
    });

    it("does not count a draft another screen opened as the pick", async () => {
      const { target, wait, slotFor } = await waitOnChooser();
      // Another screen opens a draft while the chooser is up.
      store.openNewThreadOn({
        machine: store.getState().focus ?? "local",
        host: "host_desk",
        workspace: "/home/desk/other",
      });
      await settle();
      slotFor("tray-other", store.getState().ui.newThreadPreset);
      // It closed the chooser without the chooser picking it: no pick.
      expect(await wait).toEqual({ ended: "dismissed" });
      target.resetCaptureSlots();
    });

    it("ends the wait on Escape in the real chooser", async () => {
      const { target, wait, result } = await waitOnChooser();
      await settle();
      expect(result()).toBeNull();
      fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape" });
      expect(await wait).toEqual({ ended: "dismissed" });
      target.resetCaptureSlots();
    });

    it("takes the project picked in the real chooser", async () => {
      const { target, wait, slotFor } = await waitOnChooser();
      const rows = screen.getAllByRole("option");
      const project = rows.find((row) => !/Add project|chat/i.test(row.textContent ?? ""));
      if (!project) throw new Error("no project row");
      await act(async () => {
        fireEvent.click(project);
      });
      await settle();
      slotFor("tray-picked", store.getState().ui.newThreadPreset);
      const result = await wait;
      expect("slot" in result && result.slot.trayKey).toBe("tray-picked");
      target.resetCaptureSlots();
    });

    // The sidebar's own add later on: Add project opens again and adds a
    // project, as the dialog does once its code is in.
    async function addFromSidebar() {
      const { markAdded } = await import("@/features/newThread/continueAfterAdd");
      store.openAddProject();
      markAdded(added as never, store.getState().focus);
      store.closeAddProject();
      await settle();
    }

    for (const frame of ["loading", "failed"] as const) {
      it(`attaches nothing to a later sidebar add after Escape in Add project's ${frame} frame`, async () => {
        fake.addProject.load = frame === "loading" ? "hang" : "fail";
        const { target, wait, slotFor, result } = await waitOnChooser();
        const { AddProjectDialog } = await import("@/components/shell/lazyDialogs");
        render(createElement(AddProjectDialog));
        await act(async () => {
          fireEvent.click(screen.getByText("Add project…"));
        });
        await settle();
        expect(store.getState().ui.addProjectOpen).toBe(true);
        // The real lazy wrapper's frame, not the dialog: its code never came.
        const dialog = await screen.findByRole("dialog");
        if (frame === "failed") await screen.findByRole("button", { name: /retry/i });
        fireEvent.keyDown(dialog, { key: "Escape" });
        await settle();
        expect(store.getState().ui.addProjectOpen).toBe(false);
        expect(await wait).toEqual({ ended: "dismissed" });
        // Within the capture's two minutes, the sidebar adds another project.
        await addFromSidebar();
        const draft = store.getState().ui.newThreadPreset;
        if (draft) slotFor("tray-sidebar", draft);
        await settle();
        expect(result()).toEqual({ ended: "dismissed" });
        // And the earlier "Add project…" never opens a draft for that add.
        expect(store.getState().ui.newThreadOpen).toBe(false);
        target.resetCaptureSlots();
        fake.addProject.load = "hang";
      });
    }

    it("ends the wait when Add project closes without a project", async () => {
      const { target, wait } = await waitOnChooser();
      await act(async () => {
        fireEvent.click(screen.getByText("Add project…"));
      });
      await settle();
      store.closeAddProject();
      expect(await wait).toEqual({ ended: "dismissed" });
      target.resetCaptureSlots();
    });
  });
});
