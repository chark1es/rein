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
      threadWatch: true,
      followThreads: () => undefined,
    };
    made.push(client as unknown as FakeClient);
    return client as unknown as FakeClient;
  }
  return { made, lists, overrides, makeClient };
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

import type { ReinClient } from "@/lib/client/client";

type Store = typeof import("@/lib/store/appStore");
type Groups = typeof import("./groups");
let store: Store;
let groups: Groups;

const LAPTOP = "machine:m_laptop";
const T0 = "2026-12-13T08:00:00.000Z";
const T1 = "2026-12-13T09:00:00.000Z";
const T2 = "2026-12-13T10:00:00.000Z";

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
  lastConnectedAt: 1,
  lastEventAt: null,
  latencyMs: null,
  error: null,
});

function clientNamed(name: string): FakeClient {
  const found = fake.made.find((client) => client.name === name);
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
  for (const key of Object.keys(fake.overrides)) delete fake.overrides[key];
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
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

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
    expect(sent("laptop", "pin_thread")).toEqual([{ type: "pin_thread", thread_id: "t_lap" }]);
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

  it("asks once before Unpin group, and Cancel sends nothing", async () => {
    const { setConfirmUnpin } = await import("./settings");
    const { ThreadGroupDialogs } = await import("./ThreadGroupDialogs");
    setConfirmUnpin(true);
    const pinned = group().members.map((row) => ({ ...row, pinned: true }));
    render(createElement(ThreadGroupDialogs));
    act(() => groups.requestUnpinGroup(group(), pinned));
    expect(await screen.findByRole("alertdialog")).toBeTruthy();
    expect(screen.getByText("Unpin “Beta”?")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await settle();
    expect(sent("local", "unpin_thread")).toEqual([]);
    expect(sent("laptop", "unpin_thread")).toEqual([]);
    expect(screen.queryByRole("alertdialog")).toBeNull();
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
});
