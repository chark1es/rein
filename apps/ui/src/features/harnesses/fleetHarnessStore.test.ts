import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ClientFrame,
  ClientRequest,
  HarnessKind,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  MachineSummary,
  ProtoError,
} from "@/gen";
import { ReinClient } from "@/lib/client/client";
import { ReinRequestError, toProtoError } from "@/lib/client/errors";
import type {
  ConnectionSnapshot,
  ReadyInfo,
  Transport,
  TransportHandlers,
} from "@/lib/client/types";
import { ensureNamespaces, i18n } from "@/lib/i18n";

const remote = vi.hoisted(() => ({
  machines: [] as MachineSummary[],
  activeMachineId: null as string | null,
  /** Machines whose code this device never compared (absent from its allowlist). */
  unpaired: new Set<string>(),
  /** Machines rein-connect does not link this device to. */
  unlinked: new Set<string>(),
  teardowns: [] as Array<() => void>,
  device: { id: "dev_phone" },
  shell: "phone" as "phone" | "desktop",
  /** This device's allowlist: every machine but the unpaired ones. */
  verified: {
    deviceId: "dev_phone",
    machines: new Proxy({} as Record<string, string>, {
      get: (_target, id) =>
        typeof id === "string" && !remote.unpaired.has(id) ? "key" : undefined,
    }),
  },
}));
/** The app's own connections, as the app store keeps them (ADR-115). */
const app = vi.hoisted(() => ({
  /** The computer in front: `local` or `machine:<id>`. */
  focus: null as string | null,
  /** What the front's hello said its machine is. */
  daemonMachineId: null as string | null,
  /** The front's hello: may this device update there? `null` from an older daemon. */
  allowed: true as boolean | null,
  /** Each connected computer's client, by key. */
  clients: new Map<string, unknown>(),
  changes: [] as Array<() => void>,
}));
/** The app-wide list of the front's harnesses (`harnessStore`). */
const local = vi.hoisted(() => ({
  harness: {
    rows: [] as unknown[],
    error: null as unknown,
    loading: false,
    source: null as unknown,
  },
  listeners: new Set<() => void>(),
  /** Reads of the app's list. */
  reads: 0,
  /** Whether the app's list leaves a front finish's read to a controller. */
  followed: (() => false) as () => boolean,
  set(next: Record<string, unknown>) {
    local.harness = { ...local.harness, ...next };
    for (const listener of [...local.listeners]) listener();
  },
}));

vi.mock("@/features/remote/remoteStore", () => ({
  getRemoteState: () => remote,
  machineLink: (_state: unknown, id: string) => (remote.unlinked.has(id) ? "unlinked" : "linked"),
  remoteUsesFixtures: () => false,
  remoteDescriptorFor: (id: string) => ({ machineId: id, daemonNoiseKey: "key" }),
  onAccountTeardown: (teardown: () => void) => {
    remote.teardowns.push(teardown);
    return () => undefined;
  },
  shellKind: () => remote.shell,
  useRemote: () => null,
}));
/**
 * This desktop app's own downloaded update, for Update all's last step. With
 * `real`, the app update store itself decides the restart (ADR-161): what
 * restarts is the shell's install, which the test's bridge counts.
 */
const appUpdate = vi.hoisted(() => ({ ready: null as string | null, restarts: 0, real: false }));
vi.mock("@/features/updates/appUpdateStore", async (original) => {
  const real = await original<typeof import("@/features/updates/appUpdateStore")>();
  const restart = async () => {
    appUpdate.restarts += 1;
    return { kind: "restarting" as const };
  };
  return {
    ...real,
    getAppUpdateView: () =>
      appUpdate.real
        ? real.getAppUpdateView()
        : {
            update: appUpdate.ready
              ? {
                  currentVersion: "2.1.0",
                  availableVersion: appUpdate.ready,
                  downloadedVersion: appUpdate.ready,
                  status: "downloaded",
                }
              : null,
          },
    holdAppRestart: () => (appUpdate.real ? real.holdAppRestart() : () => undefined),
    requestAppRestart: () => (appUpdate.real ? real.requestAppRestart() : restart()),
    restartWhenFree: (valid?: () => boolean) =>
      appUpdate.real ? real.restartWhenFree(valid) : restart(),
  };
});
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({
    focus: app.focus,
    daemonMachineId: app.daemonMachineId,
    connection: { status: "online" },
    selfUpdate:
      app.allowed === null
        ? null
        : {
            method: "daemon",
            blocked: null,
            allowed: app.allowed,
            busy: false,
            not_applied_version: null,
          },
  }),
  machineRef: () => {
    const machine = app.focus ?? "local";
    const client = app.clients.get(machine);
    return client ? { machine, client } : null;
  },
  // The local daemon, which the desktop restart asks and holds (ADR-161).
  getClient: () => app.clients.get(app.focus ?? "local"),
  clientFor: (key: string | null) => app.clients.get(key ?? app.focus ?? "local") ?? null,
  onClientChange: (listener: () => void) => {
    app.changes.push(listener);
    return () => undefined;
  },
  useApp: () => null,
}));
vi.mock("./harnessStore", async (original) => {
  const real = await original<typeof import("./harnessStore")>();
  return {
    ...real,
    getHarnessState: () => local.harness,
    setFinishFollowed: (check: () => boolean) => {
      local.followed = check;
    },
    subscribeHarnesses: (listener: () => void) => {
      local.listeners.add(listener);
      return () => local.listeners.delete(listener);
    },
    // The app's own list, read through whichever client is in front.
    loadHarnessVersions: async () => {
      local.reads += 1;
      const client = app.clients.get(app.focus ?? "local") as FakeHost;
      local.set({ loading: true });
      try {
        const response = await client.request({ type: "list_harness_versions" });
        local.set({ rows: response.harnesses, error: null, loading: false, source: client });
        return true;
      } catch (error) {
        local.set({ error: toProtoError(error), loading: false, source: client });
        return false;
      }
    },
  };
});

import {
  addMachineBack,
  clearRemovedMachines,
  removeMachineHere,
} from "@/features/remote/removedMachines";
import {
  applyUpdateState,
  connectAppUpdateBridgeForTests,
  getAppUpdateView,
  resetAppUpdateStoreForTests,
} from "@/features/updates/appUpdateStore";
import type { AppUpdateBridge, AppUpdateState } from "@/lib/platform/appUpdate";
import {
  clientSession,
  type HostSession,
  setSessionOpenerForTests,
} from "../hostUpdates/hostSessions";
import {
  CHECK_LIMIT_MS,
  DAEMON_INSTALL_LIMIT_MS,
  DAEMON_INSTALL_NOTICE_MS,
  DAEMON_VENDOR_INSTALL_LIMIT_MS,
  everywherePlan,
  getFleetProviders,
  INSTALL_STEP_MS,
  installMachineHarness,
  loadMachine,
  providersSkip,
  resetFleetProvidersForTests,
  retryMachine,
  setProviderScope,
  syncProviderSessions,
  THIS_MACHINE,
  UPDATE_LIVE_MS,
  UPDATE_STEP_MS,
  updateAllOnMachine,
  updateEverywhere,
  updateHarnessesEverywhere,
  updateMachineHarness,
  watchProviders,
} from "./fleetHarnessStore";
import { harnessLog, logFinished } from "./harnessLogs";

await ensureNamespaces(["settings"]);

function summary(id: string, overrides: Partial<MachineSummary> = {}): MachineSummary {
  return {
    id,
    name: id,
    online: true,
    last_seen: null,
    daemon_device_id: null,
    hosts: [{ id: `h-${id}`, name: id, kind: "host", distro: null, enabled: true }],
    addresses: [],
    ...overrides,
  };
}

function row(harness: HarnessKind, update = true): HarnessVersionInfo {
  return {
    harness,
    installed: "1.0.0",
    latest: update ? "1.1.0" : "1.0.0",
    update_available: update,
    method: { kind: "npm", package: harness, command: `npm i -g ${harness}@latest` },
    path: null,
  };
}

function snapshot(status: ConnectionSnapshot["status"]): ConnectionSnapshot {
  return {
    status,
    attempt: 0,
    transport: "relay",
    lastConnectedAt: null,
    lastEventAt: null,
    latencyMs: null,
    error: null,
  };
}

/**
 * One machine's daemon: a side session to it (`HostSession`), or the app's
 * own client for it (the `ReinClient` calls a borrowed session makes).
 */
class FakeHost implements HostSession {
  sent: ClientRequest[] = [];
  events = new Set<(event: HarnessUpdateEvent) => void>();
  setupEvents = new Set<(event: HarnessSetupEvent) => void>();
  readies = new Set<(info: ReadyInfo) => void>();
  statuses = new Set<(snapshot: ConnectionSnapshot) => void>();
  closed = false;
  /** The session holds the admin scope. */
  allowed: boolean | null = true;
  /** The handshake never comes. */
  silent = false;
  /** The handshake waits for `answer()`. */
  private held: (() => void) | null = null;
  hold = false;
  /** The update request is refused with this message. */
  refuse: string | null = null;
  /** The install request is refused with this message. */
  refuseInstall: string | null = null;
  /**
   * An older daemon: a harness already updating there is refused with
   * "already updating" (a newer one joins it).
   */
  oldDaemon = false;
  /** Harnesses whose install runs on the daemon, as it knows. */
  installing = new Set<HarnessKind>();
  status: ConnectionSnapshot["status"] = "online";
  constructor(public rows: HarnessVersionInfo[]) {}
  private info(reconnected: boolean): ReadyInfo {
    return {
      reconnected,
      selfUpdate:
        this.allowed === null
          ? null
          : {
              method: "daemon",
              blocked: null,
              allowed: this.allowed,
              busy: false,
              not_applied_version: null,
            },
    } as ReadyInfo;
  }
  ready(): Promise<ReadyInfo> {
    if (this.silent) return Promise.reject(new Error("timeout"));
    if (this.hold) {
      return new Promise((resolve) => {
        this.held = () => resolve(this.info(false));
      });
    }
    return Promise.resolve(this.info(false));
  }
  answer() {
    this.held?.();
  }
  // biome-ignore lint/suspicious/noExplicitAny: the fake answers loosely.
  async request(body: any): Promise<any> {
    this.sent.push(body);
    if (body.type === "list_harness_versions") {
      const response = {
        type: "harness_versions",
        harnesses: this.rows,
        ...(this.installsRunning === undefined ? {} : { installs_running: this.installsRunning }),
      };
      // The answer is made; what happens before it arrives runs now.
      const during = this.duringCount;
      this.duringCount = null;
      await during?.();
      return response;
    }
    if (body.type === "list_threads") {
      const during = this.duringTurns;
      this.duringTurns = null;
      await during?.();
      return {
        type: "threads",
        threads: Array.from({ length: this.turns }, (_, index) => ({
          thread_id: `t${index}`,
          active_turn_id: "turn",
        })),
      };
    }
    if (body.type === "hold_installs_for_restart") {
      if (this.noHold) throw new Error("unknown request");
      const running = this.installsRunning ?? 0;
      if (running > 0) return { type: "install_hold", held: false, installs_running: running };
      this.holds.add(body.hold_id);
      return { type: "install_hold", held: true, installs_running: 0 };
    }
    if (body.type === "release_install_hold") {
      this.holds.delete(body.hold_id);
      return { type: "ack" };
    }
    if (body.type === "install_harness") {
      if (this.refuseInstall) {
        throw new ReinRequestError({
          code: "unsupported",
          message: this.refuseInstall,
          hint: null,
        } as ProtoError);
      }
      return { type: "ack" };
    }
    if (body.type === "update_harness") {
      if (this.oldDaemon && this.installing.has(body.harness)) {
        throw new ReinRequestError({
          code: "conflict",
          message: "Codex is already updating.",
          hint: "Wait for the running update to finish.",
        } as ProtoError);
      }
      if (this.refuse) {
        throw new ReinRequestError({
          code: "forbidden",
          message: this.refuse,
          hint: null,
        } as ProtoError);
      }
      this.installing.add(body.harness);
      return { type: "ack" };
    }
    if (body.type === "get_harness_setup") {
      if (this.noSetup) throw new Error("no answer");
      return {
        type: "harness_setup",
        harnesses: this.rows.map((row) => ({
          harness: row.harness,
          installed: row.installed !== null,
          ...(row.installed ? { version: row.installed } : {}),
          sign_in: "none",
          ...(this.setupRunning.has(row.harness) ? { running: "install" } : {}),
        })),
      };
    }
    throw new Error(body.type);
  }
  /** Installs the daemon's setup state reports running. */
  setupRunning = new Set<HarnessKind>();
  /** What the daemon counts running or waiting, whoever started it; absent from an older one. */
  installsRunning: number | undefined = undefined;
  /** `get_harness_setup` does not answer. */
  noSetup = false;
  /** Turns running there, for the restart's `list_threads`. */
  turns = 0;
  /** Runs once while the next install count is on its way back. */
  duringCount: (() => void | Promise<void>) | null = null;
  /** Runs once while the next turns query is on its way back. */
  duringTurns: (() => void | Promise<void>) | null = null;
  /** A daemon too old to hold installs for a restart. */
  noHold = false;
  /** The restart holds taken and not released. */
  holds = new Set<string>();
  onHostUpdate() {
    return () => {};
  }
  onHostUpdateEvent() {
    return () => {};
  }
  onHarnessEvent(listener: (event: HarnessUpdateEvent) => void) {
    this.events.add(listener);
    return () => this.events.delete(listener);
  }
  onHarnessSetupEvent(listener: (event: HarnessSetupEvent) => void) {
    this.setupEvents.add(listener);
    return () => this.setupEvents.delete(listener);
  }
  setup(event: HarnessSetupEvent) {
    for (const listener of [...this.setupEvents]) listener(event);
  }
  installs(): string[] {
    return this.sent.flatMap((body) => (body.type === "install_harness" ? [body.harness] : []));
  }
  onReady(listener: (info: ReadyInfo) => void) {
    this.readies.add(listener);
    return () => this.readies.delete(listener);
  }
  onStatus(listener: (snapshot: ConnectionSnapshot) => void) {
    this.statuses.add(listener);
    return () => this.statuses.delete(listener);
  }
  getSnapshot(): ConnectionSnapshot {
    return snapshot(this.status);
  }
  close() {
    this.closed = true;
  }
  updates(): string[] {
    return this.sent.flatMap((body) => (body.type === "update_harness" ? [body.harness] : []));
  }
  lists(): number {
    return this.sent.filter((body) => body.type === "list_harness_versions").length;
  }
  listening(): boolean {
    return this.events.size > 0;
  }
  setStatus(status: ConnectionSnapshot["status"]) {
    this.status = status;
    for (const listener of [...this.statuses]) listener(snapshot(status));
  }
  /** The connection came back after a drop: a new handshake. */
  reconnect() {
    this.setStatus("online");
    for (const listener of [...this.readies]) listener(this.info(true));
  }
  output(harness: HarnessKind, line: string) {
    for (const listener of [...this.events]) {
      listener({ type: "output", harness, stream: "stdout", line });
    }
  }
  /** The update of `harness` ends with a failure the daemon explains. */
  fail(harness: HarnessKind) {
    this.installing.delete(harness);
    this.output(harness, "npm error code EACCES");
    for (const listener of [...this.events]) {
      listener({
        type: "finished",
        harness,
        ok: false,
        message: "The update command exited with code 243.",
        from_version: "1.0.0",
        to_version: "1.0.0",
        outcome: "failed",
        reason: "permission_denied",
      });
    }
  }
  finish(harness: HarnessKind) {
    this.installing.delete(harness);
    this.rows = this.rows.map((entry) =>
      entry.harness === harness ? { ...entry, installed: "1.1.0", update_available: false } : entry,
    );
    this.output(harness, "added 1 package");
    for (const listener of [...this.events]) {
      listener({
        type: "finished",
        harness,
        ok: true,
        message: "Updated.",
        from_version: "1.0.0",
        to_version: "1.1.0",
      });
    }
  }
}

const opened: string[] = [];
let hosts = new Map<string, FakeHost>();

/**
 * The account: `front` is the machine in front, reached through the app's
 * own client (its `FakeHost` stands for that client); the others through
 * side sessions.
 */
function account(front: string | null, entries: Array<[MachineSummary, FakeHost | null]>) {
  remote.machines = entries.map(([machine]) => machine);
  remote.activeMachineId = front;
  hosts = new Map(
    entries.flatMap(([machine, host]) => (host ? [[machine.id, host] as const] : [])),
  );
  app.focus = front ? `machine:${front}` : null;
  app.clients = new Map();
  const frontHost = front ? hosts.get(front) : undefined;
  if (front && frontHost) app.clients.set(`machine:${front}`, frontHost);
  setSessionOpenerForTests({
    open: (id, purpose) => {
      opened.push(`${id}:${purpose}`);
      return hosts.get(id) ?? null;
    },
  });
}

/** Another computer comes to the front (ADR-115); the last stays connected behind it. */
function switchTo(front: string) {
  app.focus = `machine:${front}`;
  remote.activeMachineId = front;
  const host = hosts.get(front);
  if (host) app.clients.set(app.focus, host);
  for (const listener of [...app.changes]) listener();
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

async function until(check: () => boolean) {
  for (let index = 0; index < 50 && !check(); index += 1) await tick();
  expect(check()).toBe(true);
}

/** Like `until`, over real time: Update all polls each machine every 250 ms. */
async function eventually(check: () => boolean) {
  for (let index = 0; index < 150 && !check(); index += 1) {
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  expect(check()).toBe(true);
}

const machine = (id: string) => getFleetProviders().machines[id];
const ready = (...ids: string[]) => until(() => ids.every((id) => machine(id)?.phase === "ready"));

let release: (() => void) | null = null;

beforeEach(() => {
  resetFleetProvidersForTests();
  clearRemovedMachines();
  remote.machines = [];
  remote.activeMachineId = null;
  remote.unpaired = new Set();
  remote.unlinked = new Set();
  remote.shell = "phone";
  appUpdate.ready = null;
  appUpdate.restarts = 0;
  appUpdate.real = false;
  resetAppUpdateStoreForTests();
  app.focus = null;
  app.daemonMachineId = null;
  app.allowed = true;
  app.clients = new Map();
  local.harness = { rows: [], error: null, loading: false, source: null };
  local.listeners.clear();
  local.reads = 0;
  opened.length = 0;
});

afterEach(() => {
  release?.();
  release = null;
  setSessionOpenerForTests(null);
  vi.useRealTimers();
});

describe("which machines are asked", () => {
  it("borrows the app's client for the machine in front and opens a session to each other one", async () => {
    const atlas = new FakeHost([row("opencode")]);
    const orion = new FakeHost([row("codex"), row("claude_code", false)]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
      [summary("vega", { online: false }), new FakeHost([])],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    expect(opened).toEqual(["orion:providers"]);
    expect(machine("orion")?.rows.map((entry) => entry.harness)).toEqual(["codex", "claude_code"]);
    // The front's list is the app's own.
    expect(machine("atlas")?.rows.map((entry) => entry.harness)).toEqual(["opencode"]);
    expect(local.harness.rows).toHaveLength(1);
    expect(machine("vega")).toBeUndefined();
  });

  it("never lists this desktop's own daemon twice when it is in front over loopback", async () => {
    // A signed-in desktop: its own daemon is in front as `local`, and is on
    // the account as "desk" too.
    const desk = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("claude_code")]);
    account(null, [
      [summary("desk"), null],
      [summary("orion"), orion],
    ]);
    app.focus = "local";
    app.daemonMachineId = "desk";
    app.clients.set("local", desk);
    release = watchProviders();
    await ready("desk", "orion");
    expect(opened).toEqual(["orion:providers"]);
    expect(everywherePlan()).toEqual({
      count: 2,
      machineIds: ["desk", "orion"],
      checking: false,
    });
    const run = updateEverywhere();
    await until(() => desk.updates().length === 1 && orion.updates().length === 1);
    desk.finish("codex");
    orion.finish("claude_code");
    await run;
    expect(desk.updates()).toEqual(["codex"]);
  });

  it("says why a machine is skipped", () => {
    remote.unpaired = new Set(["stranger"]);
    expect(
      providersSkip(
        summary("off", {
          hosts: [{ id: "h", name: "h", kind: "host", distro: null, enabled: false }],
        }),
      ),
    ).toBe("turnedOff");
    expect(providersSkip(summary("away", { online: false }))).toBe("offline");
    expect(providersSkip(summary("stranger"))).toBe("notPaired");
    expect(providersSkip(summary("orion"))).toBeNull();
  });

  it("asks nothing of a machine removed on this device until it is added back", async () => {
    // Trusted, online and on: only this device's removal keeps it out.
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("opencode")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion", { account_trusted: true }), orion],
    ]);
    removeMachineHere("orion");
    expect(providersSkip(summary("orion", { account_trusted: true }))).toBe("removed");
    release = watchProviders();
    await ready("atlas");
    expect(opened).toEqual([]);
    expect(machine("orion")).toBeUndefined();
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["atlas"], checking: false });
    const run = updateEverywhere();
    await until(() => atlas.updates().length === 1);
    atlas.finish("codex");
    await run;
    await updateAllOnMachine("orion");
    expect(orion.updates()).toEqual([]);
    // Add back: it is asked and counted again.
    addMachineBack("orion");
    syncProviderSessions();
    await ready("orion");
    expect(opened).toEqual(["orion:providers"]);
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["orion"], checking: false });
  });

  it("stops new work on a machine removed while its session is open, and follows what it asked", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    removeMachineHere("orion");
    syncProviderSessions();
    expect(everywherePlan().count).toBe(0);
    await updateMachineHarness("orion", "opencode");
    expect(orion.updates()).toEqual(["codex"]);
    // The install asked before still settles, then the session closes.
    orion.finish("codex");
    await until(() => orion.closed);
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("asks a linked machine the account vouches for, with no code compared here", () => {
    // The allowlist was begun and lists only Atlas; Orion joined later,
    // linked and vouched for by the account (ADR-097), as the sidebar
    // connects it (`machineSync.ts`).
    remote.unpaired = new Set(["orion", "stray"]);
    remote.unlinked = new Set(["stray"]);
    expect(providersSkip(summary("orion", { account_trusted: true }))).toBeNull();
    expect(providersSkip(summary("orion"))).toBe("notPaired");
    // rein-connect refuses an unlinked machine, vouched for or not.
    expect(providersSkip(summary("stray", { account_trusted: true }))).toBe("notPaired");
  });

  it("opens nothing while no page watches, and closes idle sessions when it closes", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    syncProviderSessions();
    await tick();
    expect(opened).toEqual([]);
    release = watchProviders();
    await ready("orion");
    release();
    release = null;
    expect(orion.closed).toBe(true);
    expect(machine("orion")).toBeUndefined();
  });

  it("opens every machine again when the page mounts, unmounts and mounts at once", async () => {
    // React StrictMode in development: effect, cleanup, effect.
    const orion = new FakeHost([row("codex")]);
    const vega = new FakeHost([row("opencode")]);
    account(null, [
      [summary("orion"), orion],
      [summary("vega"), vega],
    ]);
    const first = watchProviders();
    first();
    release = watchProviders();
    await ready("orion", "vega");
    expect(opened).toEqual(["orion:providers", "vega:providers"]);
    expect(everywherePlan()).toMatchObject({ count: 2, checking: false });
    release();
    release = null;
    expect(orion.closed && vega.closed).toBe(true);
  });

  it("closes the session of a machine that went offline", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    remote.machines = [summary("orion", { online: false })];
    syncProviderSessions();
    expect(orion.closed).toBe(true);
    expect(machine("orion")).toBeUndefined();
  });

  it("marks a machine that does not answer unreachable, and Retry asks again", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.silent = true;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => machine("orion")?.phase === "unreachable");
    orion.silent = false;
    retryMachine("orion");
    await ready("orion");
  });

  it("keeps the rows a machine last read while Retry asks it again", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    orion.setStatus("offline");
    await until(() => machine("orion")?.phase === "unreachable");
    expect(machine("orion")?.rows.map((entry) => entry.harness)).toEqual(["codex"]);
    orion.hold = true;
    retryMachine("orion");
    await tick();
    expect(machine("orion")?.phase).toBe("connecting");
    expect(machine("orion")?.rows.map((entry) => entry.harness)).toEqual(["codex"]);
  });

  it("starts the borrowed controller of a machine that could not be reached once it comes to the front", async () => {
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("opencode")]);
    orion.silent = true;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await until(() => machine("orion")?.phase === "unreachable");
    // Its side session timed out; the app's own client to it answers.
    orion.silent = false;
    switchTo("orion");
    await until(() => machine("orion")?.phase === "ready");
    expect(orion.lists()).toBeGreaterThan(0);
    expect(machine("orion")?.rows.map((entry) => entry.harness)).toEqual(["opencode"]);
  });

  it("asks the same machine again over another connection, not only after Retry", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.silent = true;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => machine("orion")?.phase === "unreachable");
    const opens = opened.length;
    // Same connection: the mark holds.
    syncProviderSessions();
    await tick();
    expect(opened.length).toBe(opens);
    // A new address: the failure was that connection's.
    orion.silent = false;
    remote.machines = [summary("orion", { addresses: ["10.0.0.9"] })];
    syncProviderSessions();
    await ready("orion");
    expect(opened.length).toBe(opens + 1);
  });

  it("lets Check again on a machine with no controller try it afresh", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.silent = true;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => machine("orion")?.phase === "unreachable");
    orion.silent = false;
    expect(await loadMachine("orion")).toBe(false);
    await ready("orion");
  });
});

describe("the Settings scope (ADR-159)", () => {
  it("asks only the computer Settings picked, from the first controller on", async () => {
    const atlas = new FakeHost([row("opencode")]);
    const orion = new FakeHost([row("codex")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    // Settings installs its scope before it starts watching.
    setProviderScope(new Set(["orion"]));
    release = watchProviders();
    await ready("orion");
    expect(opened).toEqual(["orion:providers"]);
    // The computer in front is never read for this page.
    expect(local.reads).toBe(0);
    expect(machine("atlas")).toBeUndefined();
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["orion"], checking: false });
  });

  it("plans no new work for a front still busy from an update started before the scope narrowed", async () => {
    const atlas = new FakeHost([row("opencode"), row("codex")]);
    const orion = new FakeHost([row("codex")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    // Under All computers, an update starts on atlas and is still running...
    void updateMachineHarness("atlas", "opencode");
    await until(() => atlas.updates().length === 1);
    // ...when Settings narrows to orion: atlas's busy controller stays, but
    // takes no part in Update all.
    setProviderScope(new Set(["orion"]));
    expect(everywherePlan().machineIds).toEqual(["orion"]);
    atlas.finish("opencode");
  });

  it("finishes an Update all started under All computers after Settings narrows to orion", async () => {
    // desk is in front, with Codex and OpenCode to update.
    const desk = new FakeHost([row("codex"), row("opencode")]);
    const orion = new FakeHost([row("claude_code", false)]);
    account("desk", [
      [summary("desk"), desk],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("desk", "orion");
    const run = updateEverywhere();
    // Codex runs on desk, OpenCode waits behind it...
    await until(() => desk.updates().length === 1);
    expect(machine("desk")?.queued.opencode).toBe(true);
    // ...when Settings narrows to orion: the run keeps its machines.
    setProviderScope(new Set(["orion"]));
    desk.finish(desk.updates()[0] as HarnessKind);
    await until(() => desk.updates().length === 2);
    desk.finish(desk.updates()[1] as HarnessKind);
    await run;
    expect(desk.updates().sort()).toEqual(["codex", "opencode"]);
  });

  // GPT's reproduction with each computer in front: desk has Codex running
  // and OpenCode queued when Settings narrows to orion. desk keeps its side
  // connection (or the app's, in front), both run, and the summary lists both.
  for (const front of ["desk", "orion", "atlas"]) {
    it(`finishes desk's queued update after Settings narrows to orion, ${front} in front`, async () => {
      const desk = new FakeHost([row("codex"), row("opencode")]);
      const orion = new FakeHost([row("claude_code", false)]);
      const atlas = new FakeHost([row("claude_code", false)]);
      account(front, [
        [summary("desk"), desk],
        [summary("orion"), orion],
        [summary("atlas"), atlas],
      ]);
      release = watchProviders();
      await ready("desk", "orion", "atlas");
      const run = updateEverywhere();
      await until(() => desk.updates().length === 1);
      expect(machine("desk")?.queued.opencode).toBe(true);
      setProviderScope(new Set(["orion"]));
      // desk is still connected and still has OpenCode waiting.
      expect(desk.closed).toBe(false);
      expect(machine("desk")?.queued.opencode).toBe(true);
      desk.finish(desk.updates()[0] as HarnessKind);
      await until(() => desk.updates().length === 2);
      expect(desk.closed).toBe(false);
      desk.finish(desk.updates()[1] as HarnessKind);
      const result = await run;
      expect(desk.updates().sort()).toEqual(["codex", "opencode"]);
      const reported = result.machines.find((entry) => entry.key === "desk");
      expect(Object.keys(reported?.results ?? {}).sort()).toEqual(["codex", "opencode"]);
      // Done working, outside the scope: desk's side connection goes.
      if (front !== "desk") await until(() => desk.closed);
    });
  }

  it("lets an app-wide Update all reach a computer outside Settings' scope", async () => {
    const atlas = new FakeHost([row("opencode")]);
    const orion = new FakeHost([row("codex")]);
    account(null, [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    // Settings is open, narrowed to orion: atlas has no session for the page.
    setProviderScope(new Set(["orion"]));
    release = watchProviders();
    await ready("orion");
    expect(machine("atlas")).toBeUndefined();
    // The app's own Update all names atlas.
    const run = updateHarnessesEverywhere(new Set(["atlas"]));
    await vi.waitFor(() => expect(atlas.updates()).toHaveLength(1), { timeout: 5000 });
    atlas.finish("opencode");
    await run;
    expect(atlas.updates()).toEqual(["opencode"]);
    expect(orion.updates()).toEqual([]);
  });

  it("does not wait for a computer in front that is out of scope (offline), so Update all can run", async () => {
    const atlas = new FakeHost([row("opencode")]);
    const orion = new FakeHost([row("codex")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    // Under All computers the offline front is not a target: only orion is.
    setProviderScope(new Set(["orion"]));
    release = watchProviders();
    await ready("orion");
    expect(everywherePlan().checking).toBe(false);
    const run = updateEverywhere();
    await until(() => orion.updates().length === 1);
    orion.finish("codex");
    await run;
    expect(atlas.updates()).toEqual([]);
  });
});

describe("updating on a machine", () => {
  it("runs the update on that machine's session and follows its output", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    expect(orion.updates()).toEqual(["codex"]);
    expect(machine("orion")?.updating.codex).toBe(true);
    orion.finish("codex");
    const entry = machine("orion");
    expect(entry?.updating.codex).toBe(false);
    expect(entry?.output.codex).toEqual(["added 1 package"]);
    expect(entry?.results.codex).toEqual({ ok: true, message: "Updated." });
    // The finished update re-reads the versions.
    await until(() => machine("orion")?.rows[0]?.installed === "1.1.0");
  });

  it("keeps only the most recent output lines", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    for (let index = 0; index < 250; index += 1) orion.output("codex", `line ${index}`);
    const lines = machine("orion")?.output.codex ?? [];
    expect(lines).toHaveLength(200);
    expect(lines.at(-1)).toBe("line 249");
  });

  it("never asks a session without the admin scope to update", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.allowed = false;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    expect(machine("orion")?.canUpdate).toBe(false);
    await updateMachineHarness("orion", "codex");
    await updateAllOnMachine("orion");
    expect(orion.updates()).toEqual([]);
    expect(everywherePlan()).toEqual({ count: 0, machineIds: [], checking: false });
  });

  it("holds the machine in front to the same admin rule", async () => {
    const atlas = new FakeHost([row("codex")]);
    account("atlas", [[summary("atlas"), atlas]]);
    app.allowed = false;
    release = watchProviders();
    await ready("atlas");
    expect(machine("atlas")?.canUpdate).toBe(false);
    expect(everywherePlan().count).toBe(0);
    await updateMachineHarness("atlas", "codex");
    await updateAllOnMachine("atlas");
    expect(atlas.updates()).toEqual([]);
  });

  it("lets an older daemon that does not say its scope try, and shows its refusal", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.allowed = null;
    orion.refuse = "This device lacks the admin scope.";
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    expect(machine("orion")?.canUpdate).toBeNull();
    await updateMachineHarness("orion", "codex");
    expect(machine("orion")?.results.codex).toEqual({
      ok: false,
      message: "This device lacks the admin scope.",
    });
    expect(machine("orion")?.updating.codex).toBe(false);
  });

  it("updates one machine's harnesses one at a time, past a refused one", async () => {
    const orion = new FakeHost([row("codex"), row("claude_code"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    expect(orion.updates()).toEqual(["codex"]);
    orion.finish("codex");
    orion.refuse = "Claude Code is working on a turn.";
    await until(() => orion.updates().length === 3);
    expect(machine("orion")?.results.claude_code?.ok).toBe(false);
    orion.finish("opencode");
    await run;
    expect(orion.updates()).toEqual(["codex", "claude_code", "opencode"]);
    expect(machine("orion")?.updatingAll).toBe(false);
  });

  it("keeps Update now off while the session reconnects", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    expect(machine("orion")?.online).toBe(true);
    orion.setStatus("degraded");
    expect(machine("orion")?.online).toBe(false);
    expect(everywherePlan().count).toBe(0);
    orion.setStatus("online");
    expect(machine("orion")?.online).toBe(true);
  });
});

describe("installing on a machine (ADR-161)", () => {
  const missing = (): HarnessVersionInfo => ({
    ...row("antigravity"),
    installed: null,
    update_available: false,
    install: { kind: "available", command: "curl -fsSL https://example.invalid | sh" },
  });

  it("installs a missing harness on another machine and follows it to its end", async () => {
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void installMachineHarness("orion", "antigravity");
    await until(() => orion.installs().length === 1);
    expect(machine("orion")?.installing.antigravity).toBe(true);
    expect(machine("orion")?.lastRun.antigravity).toBe("install");
    orion.setup({ type: "started", harness: "antigravity", step: "install", command: "x" });
    orion.setup({
      type: "output",
      harness: "antigravity",
      step: "install",
      stream: "stdout",
      line: "Installing…",
    });
    expect(machine("orion")?.output.antigravity).toEqual(["Installing…"]);
    const lists = orion.lists();
    const { install: _offer, ...installed } = missing();
    orion.rows = [{ ...installed, installed: "1.5.8" }];
    orion.setup({
      type: "finished",
      harness: "antigravity",
      step: "install",
      outcome: "done",
      message: "Installed Antigravity 1.5.8.",
    });
    expect(machine("orion")?.installing.antigravity).toBe(false);
    expect(machine("orion")?.results.antigravity).toEqual({
      ok: true,
      message: "Installed Antigravity 1.5.8.",
    });
    await until(() => orion.lists() > lists);
    await until(() => machine("orion")?.rows[0]?.installed === "1.5.8");
  });

  it("ignores sign-ins, and follows an install another device started", async () => {
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    orion.setup({ type: "started", harness: "antigravity", step: "sign_in", command: "x" });
    expect(machine("orion")?.installing.antigravity).toBeFalsy();
    orion.setup({ type: "started", harness: "antigravity", step: "install", command: "x" });
    expect(machine("orion")?.installing.antigravity).toBe(true);
  });

  it("shows the machine's refusal", async () => {
    const orion = new FakeHost([missing()]);
    orion.refuseInstall = "rein doesn't know how to install Antigravity here.";
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "antigravity");
    expect(machine("orion")?.installing.antigravity).toBe(false);
    expect(machine("orion")?.results.antigravity).toEqual({
      ok: false,
      message: "rein doesn't know how to install Antigravity here.",
    });
  });

  it("asks nothing of a session without the admin scope", async () => {
    const orion = new FakeHost([missing()]);
    orion.allowed = false;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "antigravity");
    expect(orion.installs()).toEqual([]);
  });

  it("settles an install it lost track of when the session reconnects", async () => {
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void installMachineHarness("orion", "antigravity");
    await until(() => orion.installs().length === 1);
    orion.setStatus("degraded");
    orion.reconnect();
    // The machine is asked where the install is: not running, not installed.
    await until(() => machine("orion")?.installing.antigravity === false);
    const entry = machine("orion");
    expect(entry?.results.antigravity).toMatchObject({ ok: false, interrupted: true });
    expect(entry?.results.antigravity?.message).toBe(
      i18n.t("settings:harnesses.installInterrupted"),
    );
  });

  /** `missing()` once its installer ran. */
  const installedNow = (version: string): HarnessVersionInfo => {
    const { install: _offer, ...row } = missing();
    return { ...row, installed: version };
  };

  it("keeps showing an install the machine still runs after the same session reconnects", async () => {
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void installMachineHarness("orion", "antigravity");
    await until(() => orion.installs().length === 1);
    orion.setupRunning.add("antigravity");
    orion.setStatus("degraded");
    orion.reconnect();
    await until(() => orion.sent.some((body) => body.type === "get_harness_setup"));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(machine("orion")?.installing.antigravity).toBe(true);
    // Its finish then arrives on the new connection.
    orion.setupRunning.clear();
    orion.rows = [installedNow("1.0.0")];
    orion.setup({
      type: "finished",
      harness: "antigravity",
      step: "install",
      outcome: "done",
      message: "Installed Antigravity 1.0.0.",
    });
    expect(machine("orion")?.results.antigravity).toMatchObject({ ok: true });
  });

  /** A finish frame dropped on a live connection must not leave Installing for ever. */
  it("settles a dropped install finish from the machine's setup state after a bounded wait", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "antigravity");
    expect(machine("orion")?.installing.antigravity).toBe(true);
    // The installer ran to the end; its `finished` never arrived.
    orion.rows = [installedNow("1.2.3")];
    await vi.advanceTimersByTimeAsync(INSTALL_STEP_MS);
    await until(() => machine("orion")?.installing.antigravity === false);
    expect(machine("orion")?.results.antigravity).toMatchObject({
      ok: true,
      message: i18n.t("settings:harnesses.installedVersion", {
        harness: "Antigravity",
        version: "1.2.3",
      }),
    });
  });

  it("settles a lost install finish when Check again reads the harness installed", async () => {
    const orion = new FakeHost([missing()]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "antigravity");
    orion.rows = [installedNow("1.2.3")];
    await loadMachine("orion");
    await until(() => machine("orion")?.installing.antigravity === false);
    expect(machine("orion")?.results.antigravity).toMatchObject({ ok: true });
  });
});

describe("the machine in front reads one list", () => {
  it("enables both batch actions when any refresh of the app's list reveals an update", async () => {
    const atlas = new FakeHost([row("codex", false)]);
    const orion = new FakeHost([row("opencode", false)]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    expect(everywherePlan().count).toBe(0);
    // A new Codex is out; the sidebar (or a client change) reads the app's
    // list again, not this page.
    atlas.rows = [row("codex")];
    const harnessStore = await import("./harnessStore");
    await harnessStore.loadHarnessVersions();
    expect(machine("atlas")?.rows[0]?.update_available).toBe(true);
    expect(everywherePlan()).toMatchObject({ count: 1, machineIds: ["atlas"] });
    const run = updateAllOnMachine("atlas");
    await until(() => atlas.updates().length === 1);
    atlas.finish("codex");
    await run;
    expect(atlas.updates()).toEqual(["codex"]);
  });

  it("goes from a failed first read to the list once Check again succeeds", async () => {
    const atlas = new FakeHost([row("codex")]);
    let fail = true;
    const request = atlas.request.bind(atlas);
    // biome-ignore lint/suspicious/noExplicitAny: the fake answers loosely.
    atlas.request = async (body: any) => {
      if (fail && body.type === "list_harness_versions") throw new Error("not connected");
      return request(body);
    };
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await until(() => machine("atlas")?.phase === "failed");
    expect(everywherePlan().count).toBe(0);
    fail = false;
    expect(await loadMachine("atlas")).toBe(true);
    expect(machine("atlas")).toMatchObject({ phase: "ready", error: null });
    expect(everywherePlan()).toMatchObject({ count: 1, machineIds: ["atlas"] });
  });

  it("ignores a read of the app's list from another machine's client", async () => {
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("opencode")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    // A list that came from Orion's client says nothing about Atlas.
    local.set({ rows: [row("claude_code")], error: null, loading: false, source: orion });
    expect(machine("atlas")?.rows.map((entry) => entry.harness)).toEqual(["codex"]);
  });

  it("reads the front's list once after its update finishes", async () => {
    const atlas = new FakeHost([row("codex")]);
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    const run = updateAllOnMachine("atlas");
    await until(() => atlas.updates().length === 1);
    const reads = local.reads;
    // The app's own list hears the same finish and leaves the read to this
    // machine's controller.
    expect(local.followed()).toBe(true);
    atlas.finish("codex");
    await run;
    expect(local.reads).toBe(reads + 1);
    // With no page and no run, the app's list reads it itself again.
    release?.();
    release = null;
    await until(() => machine("atlas") === undefined);
    expect(local.followed()).toBe(false);
  });
});

describe("one install queue per machine", () => {
  it("installs each harness once when Update now is followed by Update all", async () => {
    const orion = new FakeHost([row("opencode"), row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const single = updateMachineHarness("orion", "opencode");
    await until(() => orion.updates().length === 1);
    // Update all while OpenCode runs: Codex waits for it, and OpenCode is
    // not asked again.
    const all = updateAllOnMachine("orion");
    expect(machine("orion")?.queued.codex).toBe(true);
    await tick();
    expect(orion.updates()).toEqual(["opencode"]);
    orion.finish("opencode");
    await until(() => orion.updates().length === 2);
    orion.finish("codex");
    await Promise.all([single, all]);
    expect(orion.updates()).toEqual(["opencode", "codex"]);
    expect(machine("orion")?.queued).toEqual({});
    expect(machine("orion")?.updatingAll).toBe(false);
  });

  it("runs Update now after Update all, and once, when it is already queued", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const all = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    void updateMachineHarness("orion", "opencode");
    void updateEverywhere();
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    orion.finish("opencode");
    await all;
    expect(orion.updates()).toEqual(["codex", "opencode"]);
  });

  it("skips a harness that another device finished while it waited", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const all = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    // Another device updated OpenCode meanwhile; this one hears its finish.
    orion.finish("opencode");
    orion.finish("codex");
    await all;
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("waits for the daemon's running install after an interrupt and a retry", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    orion.oldDaemon = true;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const first = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    orion.setStatus("degraded");
    orion.reconnect();
    await first;
    // The rest of the list says it never started.
    expect(machine("orion")?.results.opencode).toMatchObject({
      interrupted: true,
      message: i18n.t("settings:harnesses.notStarted"),
    });
    // Codex still installs there. Update all again: the daemon refuses
    // Codex as already updating, and the queue waits for its finish.
    const retry = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 2);
    await tick();
    expect(orion.updates()).toEqual(["codex", "codex"]);
    expect(machine("orion")?.updating.codex).toBe(true);
    expect(machine("orion")?.results.codex).toBeUndefined();
    orion.finish("codex");
    await until(() => orion.updates().length === 3);
    expect(orion.updates()).toEqual(["codex", "codex", "opencode"]);
    orion.finish("opencode");
    await retry;
  });

  it("keeps different machines' queues running side by side", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    const vega = new FakeHost([row("codex")]);
    account(null, [
      [summary("orion"), orion],
      [summary("vega"), vega],
    ]);
    release = watchProviders();
    await ready("orion", "vega");
    const run = updateEverywhere();
    await until(() => orion.updates().length === 1 && vega.updates().length === 1);
    vega.finish("codex");
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    orion.finish("opencode");
    await run;
  });
});

describe("a session that reconnects", () => {
  it("settles the update it lost track of, reads the list again and stops its Update all", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    const lists = orion.lists();
    // The phone changed networks: the session dropped while Codex installed,
    // and its finish went with it.
    orion.setStatus("degraded");
    orion.reconnect();
    await run;
    const entry = machine("orion");
    expect(entry?.updating.codex).toBe(false);
    expect(entry?.updatingAll).toBe(false);
    expect(entry?.results.codex).toMatchObject({ ok: false, interrupted: true });
    await until(() => orion.lists() > lists);
    // The queue did not go on to OpenCode on a guess.
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("reads the front's list once the app's client first answers", async () => {
    const atlas = new FakeHost([row("codex")]);
    let fail = true;
    const request = atlas.request.bind(atlas);
    // biome-ignore lint/suspicious/noExplicitAny: the fake answers loosely.
    atlas.request = async (body: any) => {
      if (fail) throw new Error("not connected");
      return request(body);
    };
    atlas.status = "connecting";
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await until(() => machine("atlas")?.phase === "failed");
    fail = false;
    // The app's own first handshake: not a reconnect.
    for (const listener of [...atlas.readies]) {
      listener({ reconnected: false, selfUpdate: null } as ReadyInfo);
    }
    await ready("atlas");
    expect(machine("atlas")?.online).toBe(true);
  });

  it("re-reads the permissions on every handshake", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    orion.allowed = false;
    orion.reconnect();
    expect(machine("orion")?.canUpdate).toBe(false);
  });
});

describe("a session that stops retrying", () => {
  it("settles a single update as interrupted, closes, and offers Retry with the rows", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const single = updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    // The relay refused the session for good: the client gives up.
    orion.setStatus("offline");
    await single;
    const entry = machine("orion");
    expect(entry?.phase).toBe("unreachable");
    expect(entry?.updating.codex).toBe(false);
    expect(entry?.results.codex).toMatchObject({ interrupted: true });
    expect(entry?.rows.map((candidate) => candidate.harness)).toEqual(["codex"]);
    expect(orion.closed).toBe(true);
    expect(orion.listening()).toBe(false);
    // Retry opens a new session and keeps how the update ended.
    orion.closed = false;
    orion.status = "online";
    retryMachine("orion");
    await ready("orion");
    expect(opened).toEqual(["orion:providers", "orion:providers"]);
    expect(machine("orion")?.results.codex).toMatchObject({ interrupted: true });
  });

  it("settles the front's update when the app's client stops and waits for a sign-in", async () => {
    const atlas = new FakeHost([row("codex")]);
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    const single = updateMachineHarness("atlas", "codex");
    await until(() => atlas.updates().length === 1);
    // Still Atlas's client, but it stopped retrying.
    atlas.setStatus("offline");
    await single;
    expect(machine("atlas")?.updating.codex).toBe(false);
    expect(machine("atlas")?.results.codex).toMatchObject({ interrupted: true });
    expect(atlas.listening()).toBe(true);
  });

  it("stops an Update all, says what never started, and closes after the page closed", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    expect(orion.closed).toBe(false);
    orion.setStatus("offline");
    await run;
    expect(orion.closed).toBe(true);
    expect(machine("orion")).toBeUndefined();
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("closes a session whose missed finish a reconnect settled after the page closed", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    orion.setStatus("degraded");
    orion.reconnect();
    await until(() => orion.closed);
    expect(orion.listening()).toBe(false);
    expect(machine("orion")).toBeUndefined();
  });
});

describe("an install whose end never comes", () => {
  it("settles as timed out, stops the rest of the queue and closes the session after the page closed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    // The network goes; the session keeps retrying, and the page closes.
    orion.setStatus("connecting");
    release();
    release = null;
    expect(orion.closed).toBe(false);
    vi.advanceTimersByTime(UPDATE_STEP_MS);
    await run;
    await until(() => orion.closed);
    expect(orion.updates()).toEqual(["codex"]);
    expect(orion.listening()).toBe(false);
  });

  it("waits past the daemon's own notice and ceiling, read from the daemon's source", () => {
    const source = readFileSync(
      new URL("../../../../../crates/rein-daemon/src/harness_versions.rs", import.meta.url),
      "utf8",
    );
    const notice = /INSTALL_NOTICE_AFTER: Duration = Duration::from_secs\((\d+) \* 60\)/.exec(
      source,
    );
    expect(notice?.[1]).toBeDefined();
    expect(Number(notice?.[1]) * 60_000).toBe(DAEMON_INSTALL_NOTICE_MS);
    const ceiling = /INSTALL_CEILING: Duration = Duration::from_secs\((\d+) \* 60 \* 60\)/.exec(
      source,
    );
    expect(ceiling?.[1]).toBeDefined();
    expect(Number(ceiling?.[1]) * 60 * 60_000).toBe(DAEMON_INSTALL_LIMIT_MS);
    // A working daemon speaks before the first wait ends; once it has, the
    // wait runs past its ceiling.
    expect(UPDATE_STEP_MS).toBeGreaterThan(DAEMON_INSTALL_NOTICE_MS);
    expect(UPDATE_LIVE_MS).toBeGreaterThan(DAEMON_INSTALL_LIMIT_MS);

    // A vendor install keeps its own 15-minute limit (harness_setup).
    const setup = readFileSync(
      new URL("../../../../../crates/rein-harness/src/setup.rs", import.meta.url),
      "utf8",
    );
    const vendor = /INSTALL_TIMEOUT: Duration = Duration::from_secs\((\d+) \* 60\)/.exec(setup);
    expect(vendor?.[1]).toBeDefined();
    expect(Number(vendor?.[1]) * 60_000).toBe(DAEMON_VENDOR_INSTALL_LIMIT_MS);
    expect(INSTALL_STEP_MS).toBeGreaterThan(DAEMON_VENDOR_INSTALL_LIMIT_MS);
  });

  it("keeps waiting for an update that says it is still running, and runs the next one after it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    // At 15 minutes the daemon says the install is still running.
    vi.advanceTimersByTime(DAEMON_INSTALL_NOTICE_MS);
    orion.output(
      "codex",
      "The Codex update is still running after 15 minutes. rein leaves it running, so the tool is not left half-installed, and stops it only after 2 hours.",
    );
    // At 20 minutes, past the wait a silent update gets, it still runs.
    vi.advanceTimersByTime(5 * 60_000);
    expect(DAEMON_INSTALL_NOTICE_MS + 5 * 60_000).toBeGreaterThan(UPDATE_STEP_MS);
    expect(machine("orion")?.updating.codex).toBe(true);
    expect(machine("orion")?.results.codex).toBeUndefined();
    expect(orion.updates()).toEqual(["codex"]);
    // It succeeds, and the next update in the queue starts.
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    expect(machine("orion")?.results.codex?.ok).toBe(true);
    orion.finish("opencode");
    await run;
    expect(machine("orion")?.results.opencode?.ok).toBe(true);
  });

  it("calls an update that went quiet after its last line timed out only past the daemon's ceiling", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    orion.output("codex", "npm http fetch GET 200 https://registry.npmjs.org/@openai%2fcodex");
    vi.advanceTimersByTime(DAEMON_INSTALL_LIMIT_MS);
    expect(machine("orion")?.updating.codex).toBe(true);
    vi.advanceTimersByTime(UPDATE_LIVE_MS - DAEMON_INSTALL_LIMIT_MS);
    await run;
    expect(machine("orion")?.results.codex?.message).toBe(i18n.t("settings:harnesses.timedOut"));
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("never calls an install that takes 12 minutes timed out", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    vi.advanceTimersByTime(12 * 60_000);
    expect(machine("orion")?.updating.codex).toBe(true);
    expect(machine("orion")?.results.codex).toBeUndefined();
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    orion.finish("opencode");
    await run;
    expect(machine("orion")?.results.codex?.ok).toBe(true);
    expect(machine("orion")?.results.opencode?.ok).toBe(true);
  });

  it("shows the daemon's own word when it stops a hung install at its limit", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    vi.advanceTimersByTime(DAEMON_INSTALL_NOTICE_MS);
    orion.output("codex", "The Codex update is still running after 15 minutes.");
    vi.advanceTimersByTime(DAEMON_INSTALL_LIMIT_MS - DAEMON_INSTALL_NOTICE_MS);
    const stopped =
      "The Codex update did not finish within 2 hours, so rein stopped it. Check again, then try once more.";
    orion.installing.delete("codex");
    for (const listener of [...orion.events]) {
      listener({
        type: "finished",
        harness: "codex",
        ok: false,
        message: stopped,
        from_version: "1.0.0",
        to_version: "1.0.0",
      });
    }
    // The queue goes on to the next harness, not past the UI's own wait.
    await until(() => orion.updates().length === 2);
    expect(machine("orion")?.results.codex).toEqual({ ok: false, message: stopped });
    orion.finish("opencode");
    await run;
  });

  it("says so on the row, and offers Check again while the page is open", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    vi.advanceTimersByTime(UPDATE_STEP_MS);
    await run;
    const entry = machine("orion");
    expect(entry?.updating.codex).toBe(false);
    expect(entry?.updatingAll).toBe(false);
    expect(entry?.results.codex?.message).toBe(i18n.t("settings:harnesses.timedOut"));
    expect(entry?.results.opencode?.message).toBe(i18n.t("settings:harnesses.timedOutRest"));
    // The page still reads the machine; Check again asks it afresh.
    expect(orion.closed).toBe(false);
    const lists = orion.lists();
    expect(await loadMachine("orion")).toBe(true);
    expect(orion.lists()).toBe(lists + 1);
    // A `finished` heard late still settles the row.
    orion.finish("codex");
    await until(() => machine("orion")?.results.codex?.ok === true);
    expect(orion.updates()).toEqual(["codex"]);
  });
});

describe("after the page closed", () => {
  it("follows a single update to its end, then closes the session", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    expect(orion.closed).toBe(false);
    orion.finish("codex");
    await until(() => orion.closed);
    expect(machine("orion")).toBeUndefined();
  });

  it("closes the session once a machine's Update all ends", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    expect(orion.closed).toBe(false);
    orion.finish("opencode");
    await run;
    await until(() => orion.closed);
    expect(machine("orion")).toBeUndefined();
  });

  it("sends nothing more to a machine removed during its Update all, and closes once the sent install ends", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    // Removed on this device while Codex installs; no page syncs.
    removeMachineHere("orion");
    const lists = orion.lists();
    expect(orion.listening()).toBe(true);
    orion.finish("codex");
    // The install already sent settles; the one still waiting is not sent.
    expect(machine("orion")?.results.codex?.ok).toBe(true);
    expect(machine("orion")?.results.opencode?.message).toBe(
      i18n.t("settings:harnesses.notStartedSkipped"),
    );
    await run;
    await until(() => orion.closed);
    expect(orion.updates()).toEqual(["codex"]);
    expect(orion.lists()).toBe(lists);
    expect(machine("orion")).toBeUndefined();
  });

  it("stops the queue when the machine goes while the versions are read again", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    release();
    release = null;
    // Still eligible when Codex finishes, so its versions are read again;
    // removed before that read answers.
    const request = orion.request.bind(orion);
    orion.request = async (body) => {
      const answer = await request(body);
      if (body.type === "list_harness_versions") removeMachineHere("orion");
      return answer;
    };
    orion.finish("codex");
    await run;
    await until(() => orion.closed);
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("closes the session after a refused update", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.refuse = "Busy.";
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const closing = release;
    release = null;
    // The page closes while the request is on its way.
    const update = updateMachineHarness("orion", "codex");
    closing();
    await update;
    expect(orion.closed).toBe(true);
  });

  it("closes every session once Update all harnesses ends", async () => {
    const orion = new FakeHost([row("codex")]);
    const vega = new FakeHost([row("opencode")]);
    account(null, [
      [summary("orion"), orion],
      [summary("vega"), vega],
    ]);
    release = watchProviders();
    await ready("orion", "vega");
    const run = updateEverywhere();
    await until(() => orion.updates().length === 1 && vega.updates().length === 1);
    release();
    release = null;
    orion.finish("codex");
    vega.finish("opencode");
    await run;
    await until(() => orion.closed && vega.closed);
  });
});

describe("leaving the account", () => {
  it("stops every queue and closes every session, with or without a page", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    // The page is gone; the run goes on in the background.
    release();
    release = null;
    expect(orion.closed).toBe(false);
    for (const teardown of remote.teardowns) teardown();
    await run;
    expect(orion.closed).toBe(true);
    expect(getFleetProviders().machines).toEqual({});
    // Its finish after sign-out sends nothing more.
    orion.finish("codex");
    await tick();
    expect(orion.updates()).toEqual(["codex"]);
  });
});

describe("switching the machine in front", () => {
  it("keeps a run started on the front talking to that machine after a switch", async () => {
    const atlas = new FakeHost([row("codex"), row("opencode")]);
    const orion = new FakeHost([row("codex")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    const run = updateAllOnMachine("atlas");
    await until(() => atlas.updates().length === 1);
    // Orion comes to the front; Atlas stays connected behind it.
    switchTo("orion");
    // Orion finishing its own Codex says nothing about Atlas's.
    orion.finish("codex");
    await tick();
    expect(machine("atlas")?.updating.codex).toBe(true);
    expect(orion.updates()).toEqual([]);
    // Atlas's own finish moves its queue on, on Atlas.
    atlas.finish("codex");
    await until(() => atlas.updates().length === 2);
    expect(atlas.updates()).toEqual(["codex", "opencode"]);
    expect(orion.updates()).toEqual([]);
    atlas.finish("opencode");
    await run;
    // Its run over, Atlas is followed like any other machine: a session of its own.
    await until(() => opened.includes("atlas:providers"));
  });

  it("keeps a busy machine's run when it comes to the front", async () => {
    const atlas = new FakeHost([row("opencode")]);
    const orion = new FakeHost([row("codex"), row("claude_code")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    switchTo("orion");
    expect(orion.closed).toBe(false);
    orion.finish("codex");
    // The rest of its queue still runs, on the same session.
    await until(() => orion.updates().length === 2);
    orion.finish("claude_code");
    await run;
    expect(orion.updates()).toEqual(["codex", "claude_code"]);
  });

  it("marks the front's run interrupted when its connection goes", async () => {
    const atlas = new FakeHost([row("codex"), row("opencode")]);
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    const run = updateAllOnMachine("atlas");
    await until(() => atlas.updates().length === 1);
    // The connection is rebuilt (a new pairing, a sign-in): the old client
    // stops, and a new one is Atlas's.
    app.clients.delete("machine:atlas");
    atlas.setStatus("offline");
    await run;
    expect(atlas.listening()).toBe(false);
    const rebuilt = new FakeHost([row("codex"), row("opencode")]);
    app.clients.set("machine:atlas", rebuilt);
    for (const listener of [...app.changes]) listener();
    await until(() => rebuilt.lists() === 1);
    // The row says what happened instead of spinning, and nothing more was
    // sent on either client.
    expect(machine("atlas")?.results.codex).toMatchObject({ interrupted: true });
    expect(machine("atlas")?.updating.codex).not.toBe(true);
    expect(atlas.updates()).toEqual(["codex"]);
    expect(rebuilt.updates()).toEqual([]);
  });
});

/**
 * One socket to a daemon, for the real `ReinClient`: it answers the
 * handshake and the harness list, and records every install it is asked for
 * without answering it; `onUpdate` decides what happens then.
 */
class DaemonSocket implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  readonly updates: string[] = [];
  constructor(
    private readonly rows: HarnessVersionInfo[],
    private readonly onUpdate: (socket: DaemonSocket) => void,
  ) {}
  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }
  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    const reply = (body: unknown) =>
      this.handlers?.onMessage(
        JSON.stringify({ kind: "response", id: frame.id, result: { Ok: body } }),
      );
    switch (frame.body.type) {
      case "hello":
        reply({
          type: "hello",
          protocol_version: 1,
          server_version: "test",
          device_id: "dev_test",
          daemon_machine_id: "orion",
          local_host: "host_test",
          hosts: [],
          daemon_timezone: "UTC",
        });
        return;
      case "subscribe":
        reply({ type: "subscribed", replay_through: 0 });
        return;
      case "list_harness_versions":
        reply({ type: "harness_versions", harnesses: this.rows });
        return;
      case "update_harness":
        this.updates.push(frame.body.harness);
        this.onUpdate(this);
        return;
      default:
        return;
    }
  }
  close(): void {}
  drop(): void {
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }
}

describe("a request whose answer is lost", () => {
  it("stops the queue when the connection drops before the acknowledgement, and sends nothing on the next socket", async () => {
    const sockets: DaemonSocket[] = [];
    const client = new ReinClient({
      transportLabel: "mock",
      topics: ["hosts"],
      reconnect: { baseMs: 1, jitter: 0, maxAttempts: 4 },
      transportFactory: () => {
        // The first socket drops once Codex is sent, before its ack.
        const socket = new DaemonSocket([row("codex"), row("opencode")], (current) => {
          if (current === sockets[0]) queueMicrotask(() => current.drop());
        });
        sockets.push(socket);
        return socket;
      },
    });
    remote.machines = [summary("orion")];
    remote.activeMachineId = null;
    setSessionOpenerForTests({
      open: () => {
        client.start();
        return clientSession(client);
      },
    });
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await run;
    // The next socket came up and the list was read again over it.
    await until(() => sockets.length >= 2 && machine("orion")?.online === true);
    await tick();
    expect(sockets[0]?.updates).toEqual(["codex"]);
    expect(sockets.slice(1).flatMap((socket) => socket.updates)).toEqual([]);
    expect(machine("orion")?.results.codex).toMatchObject({ ok: false, interrupted: true });
    expect(machine("orion")?.results.codex?.message).toBe(i18n.t("settings:harnesses.interrupted"));
    expect(machine("orion")?.results.opencode?.message).toBe(
      i18n.t("settings:harnesses.notStarted"),
    );
    expect(machine("orion")?.updatingAll).toBe(false);
    expect(machine("orion")?.queued).toEqual({});
    release();
    release = null;
    client.stop();
  });

  it("goes on past the daemon's own refusal", async () => {
    const orion = new FakeHost([row("codex"), row("opencode")]);
    orion.refuse = "Codex is working on a turn.";
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 2);
    expect(orion.updates()).toEqual(["codex", "opencode"]);
    await run;
  });
});

describe("Update all harnesses, as one joined run (ADR-161)", () => {
  it("joins a running Update all instead of returning at once", async () => {
    const atlas = new FakeHost([row("codex")]);
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    let firstDone = false;
    const first = updateEverywhere().then(() => {
      firstDone = true;
    });
    await until(() => atlas.updates().length === 1);
    let secondDone = false;
    const second = updateHarnessesEverywhere(new Set(["atlas"])).then(() => {
      secondDone = true;
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(secondDone).toBe(false);
    expect(atlas.updates()).toEqual(["codex"]);
    atlas.finish("codex");
    await Promise.all([first, second]);
    expect(firstDone && secondDone).toBe(true);
  });

  it("runs the machines that answered by the deadline and names the rest", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const atlas = new FakeHost([row("codex")]);
    const slow = new FakeHost([row("opencode")]);
    slow.hold = true;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("slow"), slow],
    ]);
    const run = updateHarnessesEverywhere(new Set(["atlas", "slow"]));
    await vi.advanceTimersByTimeAsync(CHECK_LIMIT_MS + 500);
    await until(() => atlas.updates().length === 1);
    atlas.finish("codex");
    const result = await run;
    expect(result.machines.map((machine) => machine.key)).toEqual(["atlas"]);
    expect(result.unresolved).toEqual(["slow"]);
    expect(slow.updates()).toEqual([]);
  });

  it("waits for every harness run on its machines, one started elsewhere included", async () => {
    const atlas = new FakeHost([row("codex"), row("opencode")]);
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    // Update now on the Harnesses page, then Update all in Machines.
    void updateMachineHarness("atlas", "codex");
    await until(() => atlas.updates().length === 1);
    let done = false;
    const run = updateHarnessesEverywhere(new Set(["atlas"])).then(() => {
      done = true;
    });
    atlas.finish("codex");
    await until(() => atlas.updates().length === 2);
    expect(done).toBe(false);
    atlas.finish("opencode");
    await run;
    expect(done).toBe(true);
  });

  it("returns another machine's failure, and keeps its log after the page is gone", async () => {
    const atlas = new FakeHost([]);
    const orion = new FakeHost([row("codex")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    // No page is open: Update all opens the controllers for its run.
    const run = updateHarnessesEverywhere(new Set(["atlas", "orion"]));
    await eventually(() => orion.updates().length === 1);
    orion.fail("codex");
    const result = await run;
    const orionRun = result.machines.find((machine) => machine.key === "orion");
    expect(orionRun?.results.codex).toMatchObject({
      ok: false,
      outcome: "failed",
      reason: "permission_denied",
    });
    // The run's controllers closed with it; its log stays.
    expect(getFleetProviders().machines.orion).toBeUndefined();
    expect(harnessLog("orion", "codex")?.lines).toContain("npm error code EACCES");
    // A page opened later (from the pill) shows it.
    release = watchProviders();
    await ready("atlas", "orion");
    expect(machine("orion")?.results.codex).toMatchObject({ reason: "permission_denied" });
    expect(machine("orion")?.output.codex).toContain("npm error code EACCES");
  });

  it("sends nothing once the account it started on was left", async () => {
    const atlas = new FakeHost([row("codex")]);
    account("atlas", [[summary("atlas"), atlas]]);
    let current = true;
    const run = updateHarnessesEverywhere(new Set(["atlas"]), () => current);
    current = false;
    const result = await run;
    expect(result.machines).toEqual([]);
    expect(atlas.updates()).toEqual([]);
  });
});

describe("Update all harnesses", () => {
  it("updates the machine in front and every other reachable machine together", async () => {
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("claude_code")]);
    const vega = new FakeHost([row("opencode")]);
    const viewer = new FakeHost([row("codex")]);
    viewer.allowed = false;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
      [summary("vega"), vega],
      [summary("viewer"), viewer],
    ]);
    release = watchProviders();
    await ready("atlas", "orion", "vega", "viewer");
    expect(everywherePlan()).toEqual({
      count: 3,
      machineIds: ["atlas", "orion", "vega"],
      checking: false,
    });
    const run = updateEverywhere();
    expect(getFleetProviders().everywhere).toBe(true);
    await until(() => [atlas, orion, vega].every((host) => host.updates().length === 1));
    expect(viewer.updates()).toEqual([]);
    atlas.finish("codex");
    orion.finish("claude_code");
    vega.finish("opencode");
    await run;
    expect(getFleetProviders().everywhere).toBe(false);
  });

  it("plans and sends nothing new to a machine turned off while it installs, and still follows that install", async () => {
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("codex"), row("opencode")]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    void updateMachineHarness("orion", "codex");
    await until(() => orion.updates().length === 1);
    // Orion is switched off for the account, and the page syncs.
    remote.machines = [
      summary("atlas"),
      summary("orion", {
        hosts: [{ id: "h-orion", name: "orion", kind: "host", distro: null, enabled: false }],
      }),
    ];
    syncProviderSessions();
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["atlas"], checking: false });
    const run = updateEverywhere();
    await until(() => atlas.updates().length === 1);
    // Neither the fleet batch nor Orion's own Update all adds to it.
    await updateAllOnMachine("orion");
    await updateMachineHarness("orion", "opencode");
    expect(getFleetProviders().machines.orion?.queued).toEqual({});
    // The install asked before still settles over its listener, and then the
    // session to a machine that takes no work closes.
    expect(orion.listening()).toBe(true);
    orion.finish("codex");
    atlas.finish("codex");
    await run;
    await until(() => orion.closed);
    expect(orion.updates()).toEqual(["codex"]);
  });

  it("waits for a slow machine instead of leaving it out", async () => {
    const atlas = new FakeHost([row("codex")]);
    const slow = new FakeHost([row("opencode")]);
    slow.hold = true;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("slow"), slow],
    ]);
    release = watchProviders();
    await ready("atlas");
    // The front answered; the relay machine has not yet.
    expect(everywherePlan()).toMatchObject({ count: 1, checking: true });
    await updateEverywhere();
    expect(atlas.updates()).toEqual([]);
    slow.answer();
    await ready("slow");
    expect(everywherePlan()).toEqual({
      count: 2,
      machineIds: ["atlas", "slow"],
      checking: false,
    });
  });

  it("stops waiting for a machine that never answers", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const atlas = new FakeHost([row("codex")]);
    const stuck = new FakeHost([row("opencode")]);
    stuck.hold = true;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("stuck"), stuck],
    ]);
    release = watchProviders();
    await ready("atlas");
    expect(everywherePlan().checking).toBe(true);
    vi.advanceTimersByTime(CHECK_LIMIT_MS);
    expect(machine("stuck")?.phase).toBe("unreachable");
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["atlas"], checking: false });
  });

  it("gives no new work to this desktop's own daemon while its account switch is off", async () => {
    // Reached over loopback (the app is connected to it), switched off for
    // the account.
    const desk = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("claude_code")]);
    account(null, [
      [
        summary("desk", {
          hosts: [{ id: "h-desk", name: "desk", kind: "host", distro: null, enabled: false }],
        }),
        null,
      ],
      [summary("orion"), orion],
    ]);
    app.focus = "local";
    app.daemonMachineId = "desk";
    app.clients.set("local", desk);
    release = watchProviders();
    await ready("desk", "orion");
    expect(everywherePlan()).toEqual({ count: 1, machineIds: ["orion"], checking: false });
    await updateAllOnMachine("desk");
    await updateMachineHarness("desk", "codex");
    const run = updateEverywhere();
    await until(() => orion.updates().length === 1);
    orion.finish("claude_code");
    await run;
    expect(desk.updates()).toEqual([]);
  });

  it("gives work to a front on no account: the desktop's own daemon before it names its machine", async () => {
    const desk = new FakeHost([row("codex")]);
    account(null, []);
    app.focus = "local";
    app.clients.set("local", desk);
    release = watchProviders();
    await ready(THIS_MACHINE);
    const run = updateAllOnMachine(THIS_MACHINE);
    await until(() => desk.updates().length === 1);
    desk.finish("codex");
    await run;
    expect(desk.updates()).toEqual(["codex"]);
  });

  it("leaves the machine in front out while it is offline", async () => {
    const atlas = new FakeHost([row("codex")]);
    atlas.status = "offline";
    account("atlas", [[summary("atlas"), atlas]]);
    release = watchProviders();
    await ready("atlas");
    expect(everywherePlan().count).toBe(0);
  });
});

describe("Update all reports this run only (ADR-161)", () => {
  it("names a machine that answers while the others update", async () => {
    const atlas = new FakeHost([row("codex")]);
    const slow = new FakeHost([row("opencode")]);
    slow.hold = true;
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("slow"), slow],
    ]);
    release = watchProviders();
    await ready("atlas");
    const run = updateEverywhere(new Set(["atlas", "slow"]));
    await until(() => atlas.updates().length === 1);
    // Slow answers, with an update, while Atlas updates.
    slow.answer();
    await ready("slow");
    atlas.finish("codex");
    const result = await run;
    expect(result.machines.map((entry) => entry.key)).toEqual(["atlas"]);
    expect(result.unresolved).toEqual(["slow"]);
    expect(slow.updates()).toEqual([]);
  });

  it("never reports an earlier run's result as this one's", async () => {
    logFinished("orion", "claude_code", "update", { ok: false, message: "an earlier failure" });
    const orion = new FakeHost([row("codex"), row("claude_code")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    const run = updateEverywhere(new Set(["orion"]));
    await until(() => orion.updates().length === 1);
    // Another tool updates Claude Code meanwhile: the queue skips it.
    orion.rows = orion.rows.map((entry) =>
      entry.harness === "claude_code"
        ? { ...entry, installed: "1.1.0", update_available: false }
        : entry,
    );
    orion.finish("codex");
    const result = await run;
    expect(orion.updates()).toEqual(["codex"]);
    expect(Object.keys(result.machines[0]?.results ?? {})).toEqual(["codex"]);
  });

  it("keeps the log of a run on a machine that moved behind the front", async () => {
    const atlas = new FakeHost([row("codex")]);
    const orion = new FakeHost([row("opencode", false)]);
    account("atlas", [
      [summary("atlas"), atlas],
      [summary("orion"), orion],
    ]);
    release = watchProviders();
    await ready("atlas", "orion");
    const run = updateMachineHarness("atlas", "codex");
    await until(() => atlas.updates().length === 1);
    // Orion comes to the front; Atlas's client stays connected behind it,
    // and the sidebar's activity follows Orion's frames now.
    switchTo("orion");
    atlas.output("codex", "after the switch");
    atlas.finish("codex");
    await run;
    expect(harnessLog("atlas", "codex")?.lines).toContain("after the switch");
    expect(harnessLog("atlas", "codex")?.result?.ok).toBe(true);
  });
});

describe("an install the machine still runs (ADR-161)", () => {
  /** Runs the bounded wait and both rechecks of an install that keeps running. */
  async function settleUnresolved(asked: () => number) {
    await vi.advanceTimersByTimeAsync(UPDATE_STEP_MS);
    await until(() => asked() === 1);
    await vi.advanceTimersByTimeAsync(2 * 60_000);
    await until(() => asked() === 2);
    await vi.advanceTimersByTimeAsync(2 * 60_000);
    await until(() => asked() === 3);
    await until(() => machine("orion")?.installing.codex === false);
  }

  it("is asked about once until its recheck comes, whatever Check again reads", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const missing: HarnessVersionInfo = {
      ...row("codex", false),
      installed: null,
      install: { kind: "available", command: "curl … | sh" },
    };
    const orion = new FakeHost([missing]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "codex");
    // The installer puts its executable in place before its step ends.
    orion.rows = [row("codex", false)];
    orion.setupRunning.add("codex");
    const asked = () => orion.sent.filter((body) => body.type === "get_harness_setup").length;
    await loadMachine("orion");
    await until(() => asked() === 1);
    for (let index = 0; index < 20; index += 1) await tick();
    await loadMachine("orion");
    for (let index = 0; index < 20; index += 1) await tick();
    expect(asked()).toBe(1);
    expect(machine("orion")?.installing.codex).toBe(true);
    // The recheck comes.
    await vi.advanceTimersByTimeAsync(2 * 60_000);
    await until(() => asked() === 2);
    expect(machine("orion")?.installing.codex).toBe(true);

    // GPT r3 P2-3: the third answer still says running. The rechecks are
    // used up, but the executable on disk is no proof the install ended.
    await vi.advanceTimersByTimeAsync(2 * 60_000);
    await until(() => asked() === 3);
    await until(() => machine("orion")?.installing.codex === false);
    expect(machine("orion")?.results.codex).toEqual({
      ok: false,
      interrupted: true,
      message: "The machine still reports this install running. Check again to see how it went.",
    });

    // Then its own end comes, a failure: that is what the row says.
    orion.setupRunning.delete("codex");
    orion.setup({
      type: "finished",
      harness: "codex",
      step: "install",
      outcome: "failed",
      message: "The installer exited with code 1.",
    });
    await until(
      () => machine("orion")?.results.codex?.message === "The installer exited with code 1.",
    );
    expect(machine("orion")?.results.codex?.ok).toBe(false);
  });

  /**
   * GPT r4 P2-2: past every recheck the row is left unresolved, and its
   * `finished` never comes. Check again asks the machine about it once
   * more, though this app no longer shows it running, and a settled answer
   * replaces the unresolved line.
   */
  it("is asked about again by Check again once the rechecks are used up", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const missing: HarnessVersionInfo = {
      ...row("codex", false),
      installed: null,
      install: { kind: "available", command: "curl … | sh" },
    };
    const orion = new FakeHost([missing]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "codex");
    orion.setupRunning.add("codex");
    const asked = () => orion.sent.filter((body) => body.type === "get_harness_setup").length;
    // The bounded wait asks first, then two rechecks.
    await settleUnresolved(asked);
    const exhausted = asked();
    expect(machine("orion")?.results.codex?.message).toBe(
      "The machine still reports this install running. Check again to see how it went.",
    );

    // Still running: two Check agains together ask once, and it stays.
    await Promise.all([loadMachine("orion"), loadMachine("orion")]);
    expect(asked()).toBe(exhausted + 1);
    expect(machine("orion")?.results.codex?.message).toBe(
      "The machine still reports this install running. Check again to see how it went.",
    );

    // It ended there with no executable, and its end was lost.
    orion.setupRunning.delete("codex");
    await loadMachine("orion");
    expect(asked()).toBe(exhausted + 2);
    expect(machine("orion")?.results.codex).toEqual({
      ok: false,
      interrupted: true,
      message:
        "Lost track of this install when the connection dropped. Check again to see how it went.",
    });
    // Settled: Check again reads the versions and asks nothing more.
    await loadMachine("orion");
    expect(asked()).toBe(exhausted + 2);
  });

  it("asks Check again about an unresolved install that is installed now", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const missing: HarnessVersionInfo = {
      ...row("codex", false),
      installed: null,
      install: { kind: "available", command: "curl … | sh" },
    };
    const orion = new FakeHost([missing]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await ready("orion");
    await installMachineHarness("orion", "codex");
    orion.setupRunning.add("codex");
    await settleUnresolved(
      () => orion.sent.filter((body) => body.type === "get_harness_setup").length,
    );
    orion.rows = [row("codex", false)];
    orion.setupRunning.delete("codex");
    await loadMachine("orion");
    expect(machine("orion")?.results.codex?.ok).toBe(true);
    expect(machine("orion")?.results.codex?.interrupted).toBeUndefined();
  });
});

describe("Update all and this app's restart (ADR-161)", () => {
  async function hostStore() {
    const store = await import("../hostUpdates/hostUpdateStore");
    store.resetHostUpdatesForTests();
    store.setLoopbackForTests(async () => ({ machineId: "desk", version: "2.1.0" }));
    return store;
  }

  it("leaves the restart to the person while a queued install outlasts the wait", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    remote.shell = "desktop";
    appUpdate.ready = "2.2.0";
    const missing: HarnessVersionInfo = {
      ...row("codex", false),
      installed: null,
      install: { kind: "available", command: "curl … | sh" },
    };
    const desk = new FakeHost([missing]);
    desk.installsRunning = 1;
    account("desk", [[summary("desk"), desk]]);
    const store = await hostStore();
    const all = store.updateAll();
    // An install started from another device; it waits behind another one
    // for the machine's slot, so it runs past Update all's wait.
    await eventually(() => desk.setupEvents.size > 0);
    desk.setup({ type: "started", harness: "codex", step: "install", command: "curl … | sh" });
    desk.setupRunning.add("codex");
    await vi.advanceTimersByTimeAsync(UPDATE_STEP_MS + CHECK_LIMIT_MS);
    expect(await all).toBe("done");
    expect(appUpdate.restarts).toBe(0);
    expect(store.getHostUpdates().harnessRun).toMatchObject({
      stillRunning: ["desk"],
      restartWaiting: true,
    });
    // The person restarts once they read it.
    await store.restartAfterUpdateAll();
    expect(appUpdate.restarts).toBe(1);
  });

  it("asks this app's machine itself right before the restart", async () => {
    remote.shell = "desktop";
    appUpdate.ready = "2.2.0";
    const desk = new FakeHost([row("codex", false)]);
    // An update another device started there: this app never saw it begin.
    desk.installsRunning = 1;
    account("desk", [[summary("desk"), desk]]);
    const store = await hostStore();
    await store.updateAll();
    expect(appUpdate.restarts).toBe(0);
    expect(store.getHostUpdates().harnessRun?.restartWaiting).toBe(true);

    // Nothing runs there: Update all restarts this app by itself.
    desk.installsRunning = 0;
    await store.updateAll();
    expect(appUpdate.restarts).toBe(1);
  });
});

describe("Update all's restart decides with this computer's daemon (ADR-161)", () => {
  async function hostStore() {
    const store = await import("../hostUpdates/hostUpdateStore");
    store.resetHostUpdatesForTests();
    store.setLoopbackForTests(async () => ({ machineId: "desk", version: "2.1.0" }));
    return store;
  }

  /**
   * The desktop shell with 2.2.0 downloaded, and the real app update store
   * deciding the restart. Its install is the restart; here it reports a
   * failure, so the page lives on and the hold is given back.
   */
  function shellWithUpdate() {
    appUpdate.real = true;
    remote.shell = "desktop";
    const downloaded: AppUpdateState = {
      enabled: true,
      status: "downloaded",
      currentVersion: "2.1.0",
      availableVersion: "2.2.0",
      downloadedVersion: "2.2.0",
      releaseNotes: null,
      downloadPercent: 100,
      checkedAt: null,
      message: null,
      errorContext: null,
      canRetry: true,
      autoCheck: true,
      notAppliedVersion: null,
      revision: 1,
    };
    const install = vi.fn(async (): Promise<AppUpdateState> => downloaded);
    const bridge: AppUpdateBridge = {
      state: async () => downloaded,
      check: async () => downloaded,
      download: async () => downloaded,
      install,
      setAuto: async () => downloaded,
      onState: async () => () => undefined,
    };
    connectAppUpdateBridgeForTests(bridge);
    applyUpdateState(downloaded);
    return { installs: () => install.mock.calls.length, install, downloaded };
  }

  /** This app's machine, in front, with nothing to update. */
  async function desk() {
    const host = new FakeHost([row("codex", false)]);
    host.installsRunning = 0;
    account("desk", [[summary("desk"), host]]);
    release = watchProviders();
    await ready("desk");
    return host;
  }

  it("restarts by itself, holding installs closed, when nothing runs here", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    const store = await hostStore();
    expect(await store.updateAll()).toBe("done");
    expect(shell.installs()).toBe(1);
    const held = host.sent.filter((body) => body.type === "hold_installs_for_restart");
    expect(held).toHaveLength(1);
    // The shell reported a failure: the hold is given back.
    expect(host.holds.size).toBe(0);
    expect(host.sent.at(-1)).toMatchObject({ type: "release_install_hold" });
  });

  /**
   * GPT r4 nit: the shell answers the install only when it did not happen.
   * With the download still there, the notice keeps its "Restart to update",
   * whether the bridge call was rejected or returned the failure.
   */
  it("keeps the notice's restart when the shell refuses or fails the install", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    const store = await hostStore();
    expect(await store.updateAll()).toBe("done");
    expect(shell.installs()).toBe(1);
    expect(store.getHostUpdates().harnessRun?.restartWaiting).toBe(true);

    shell.install.mockRejectedValueOnce(new Error("the shell is busy"));
    await store.restartAfterUpdateAll();
    expect(shell.installs()).toBe(2);
    expect(store.getHostUpdates().harnessRun?.restartWaiting).toBe(true);

    shell.install.mockResolvedValueOnce({
      ...shell.downloaded,
      status: "error",
      errorContext: "install",
      message: "could not stop reind",
      revision: 2,
    });
    await store.restartAfterUpdateAll();
    expect(shell.installs()).toBe(3);
    expect(store.getHostUpdates().harnessRun?.restartWaiting).toBe(true);
    // Every hold was given back.
    expect(host.holds.size).toBe(0);
  });

  it("counts an install whose start frame comes while the last count is on its way", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    const store = await hostStore();
    // Another device starts OpenCode's install after the daemon made the count.
    host.duringCount = () => {
      host.installsRunning = 1;
      host.setup({ type: "started", harness: "opencode", step: "install", command: "curl … | sh" });
    };
    expect(await store.updateAll()).toBe("done");
    expect(host.duringCount).toBeNull();
    expect(machine("desk")?.installing.opencode).toBe(true);
    // The controller saw the start after the count: the restart waits and
    // says why, without even asking the daemon to hold.
    expect(shell.installs()).toBe(0);
    expect(host.sent.some((body) => body.type === "hold_installs_for_restart")).toBe(false);
    expect(store.getHostUpdates().harnessRun).toMatchObject({
      restartWaiting: true,
      restartBlock: "installs",
    });
  });

  it("holds off when an install is admitted while the turns are counted", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    const store = await hostStore();
    // Every count said nothing runs; then, during the turns query, another
    // device's install is admitted there.
    host.duringTurns = () => {
      host.installsRunning = 1;
    };
    expect(await store.updateAll()).toBe("done");
    expect(shell.installs()).toBe(0);
    expect(store.getHostUpdates().harnessRun).toMatchObject({
      restartWaiting: true,
      restartBlock: "installs",
    });
    expect(host.holds.size).toBe(0);

    // "Restart to update" checks again: the install still runs, so the
    // question opens and says the restart stops it.
    await store.restartAfterUpdateAll();
    expect(shell.installs()).toBe(0);
    expect(getAppUpdateView()).toMatchObject({ confirming: true, runningInstalls: 1 });
    expect(store.getHostUpdates().harnessRun?.restartWaiting).toBe(true);

    // Once it ends, the same button restarts.
    host.installsRunning = 0;
    await store.restartAfterUpdateAll();
    expect(shell.installs()).toBe(1);
  });

  /**
   * GPT r4 nit: the account is left while the restart asks this computer
   * what runs. Nothing more goes out for the old account: no hold, no install.
   */
  it("stops the restart when the account is left during the turns query", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    const store = await hostStore();
    host.duringTurns = () => {
      for (const teardown of remote.teardowns) teardown();
    };
    await store.updateAll();
    expect(shell.installs()).toBe(0);
    expect(host.sent.some((body) => body.type === "hold_installs_for_restart")).toBe(false);
    expect(host.holds.size).toBe(0);
    expect(store.getHostUpdates().harnessRun).toBeNull();
  });

  it("leaves the restart to the person when the daemon cannot hold installs", async () => {
    const shell = shellWithUpdate();
    const host = await desk();
    host.noHold = true;
    const store = await hostStore();
    expect(await store.updateAll()).toBe("done");
    expect(shell.installs()).toBe(0);
    expect(store.getHostUpdates().harnessRun).toMatchObject({
      restartWaiting: true,
      restartBlock: "unknown",
    });
  });
});
