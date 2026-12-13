import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type {
  ClientRequest,
  HarnessKind,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  MachineSummary,
  ProtoError,
} from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import type { ReadyInfo } from "@/lib/client/types";

const remote = vi.hoisted(() => ({
  machines: [] as MachineSummary[],
  activeMachineId: null as string | null,
  unpaired: new Set<string>(),
}));
const local = vi.hoisted(() => ({
  rows: [] as unknown[],
  online: true,
  updateAll: vi.fn((_harnesses: string[]) => Promise.resolve()),
}));

vi.mock("@/features/remote/remoteStore", () => ({
  getRemoteState: () => remote,
  machineVerified: (_state: unknown, id: string) => (remote.unpaired.has(id) ? "no" : "unknown"),
  remoteUsesFixtures: () => false,
  remoteDescriptorFor: () => null,
  shellKind: () => "phone",
  useRemote: () => null,
}));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ connection: { status: local.online ? "online" : "offline" } }),
  getClient: () => null,
  onClientChange: () => () => {},
  useApp: () => null,
}));
vi.mock("./harnessStore", async (original) => {
  const real = await original<typeof import("./harnessStore")>();
  return {
    ...real,
    getHarnessState: () => ({ rows: local.rows }),
    updateAllHarnesses: local.updateAll,
  };
});

import { type HostSession, setSessionOpenerForTests } from "../hostUpdates/hostSessions";
import {
  everywherePlan,
  getFleetProviders,
  providersSkip,
  resetFleetProvidersForTests,
  retryMachine,
  syncProviderSessions,
  updateAllOnMachine,
  updateEverywhere,
  updateMachineHarness,
  watchProviders,
} from "./fleetHarnessStore";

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

/** One machine's daemon as the providers page sees it. */
class FakeHost implements HostSession {
  sent: ClientRequest[] = [];
  events = new Set<(event: HarnessUpdateEvent) => void>();
  closed = false;
  /** The session holds the admin scope. */
  allowed: boolean | null = true;
  /** The handshake never comes. */
  silent = false;
  /** The update request is refused with this message. */
  refuse: string | null = null;
  constructor(public rows: HarnessVersionInfo[]) {}
  ready(): Promise<ReadyInfo> {
    if (this.silent) return Promise.reject(new Error("timeout"));
    return Promise.resolve({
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
    } as ReadyInfo);
  }
  // biome-ignore lint/suspicious/noExplicitAny: the fake answers loosely.
  async request(body: any): Promise<any> {
    this.sent.push(body);
    if (body.type === "list_harness_versions") {
      return { type: "harness_versions", harnesses: this.rows };
    }
    if (body.type === "update_harness") {
      if (this.refuse) {
        throw new ReinRequestError({
          code: "forbidden",
          message: this.refuse,
          hint: null,
        } as ProtoError);
      }
      return { type: "ack" };
    }
    throw new Error(body.type);
  }
  onHostUpdate() {
    return () => {};
  }
  onHarnessEvent(listener: (event: HarnessUpdateEvent) => void) {
    this.events.add(listener);
    return () => this.events.delete(listener);
  }
  onReady() {
    return () => {};
  }
  onStatus() {
    return () => {};
  }
  close() {
    this.closed = true;
  }
  updates(): string[] {
    return this.sent.flatMap((body) => (body.type === "update_harness" ? [body.harness] : []));
  }
  finish(harness: HarnessKind) {
    this.rows = this.rows.map((entry) =>
      entry.harness === harness ? { ...entry, installed: "1.1.0", update_available: false } : entry,
    );
    for (const listener of [...this.events]) {
      listener({ type: "output", harness, stream: "stdout", line: "added 1 package" });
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

function account(active: string | null, entries: Array<[MachineSummary, FakeHost | null]>) {
  remote.machines = entries.map(([machine]) => machine);
  remote.activeMachineId = active;
  hosts = new Map(
    entries.flatMap(([machine, host]) => (host ? [[machine.id, host] as const] : [])),
  );
  setSessionOpenerForTests({
    open: (id, purpose) => {
      opened.push(`${id}:${purpose}`);
      return hosts.get(id) ?? null;
    },
  });
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

async function until(check: () => boolean) {
  for (let index = 0; index < 50 && !check(); index += 1) await tick();
  expect(check()).toBe(true);
}

let release: (() => void) | null = null;

beforeEach(() => {
  resetFleetProvidersForTests();
  remote.machines = [];
  remote.activeMachineId = null;
  remote.unpaired = new Set();
  local.rows = [];
  local.online = true;
  local.updateAll.mockClear();
  opened.length = 0;
});

afterEach(() => {
  release?.();
  release = null;
  setSessionOpenerForTests(null);
});

describe("which machines are asked", () => {
  it("opens a providers session to every other reachable machine, not the connected one", async () => {
    const orion = new FakeHost([row("codex"), row("claude_code", false)]);
    account("atlas", [
      [summary("atlas"), new FakeHost([])],
      [summary("orion"), orion],
      [summary("vega", { online: false }), new FakeHost([])],
    ]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    expect(opened).toEqual(["orion:providers"]);
    expect(getFleetProviders().machines.orion?.rows.map((entry) => entry.harness)).toEqual([
      "codex",
      "claude_code",
    ]);
    expect(getFleetProviders().machines.atlas).toBeUndefined();
    expect(getFleetProviders().machines.vega).toBeUndefined();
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

  it("opens nothing while no page watches, and closes idle sessions when it closes", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    syncProviderSessions();
    await tick();
    expect(opened).toEqual([]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    release();
    release = null;
    expect(orion.closed).toBe(true);
    expect(getFleetProviders().machines.orion).toBeUndefined();
  });

  it("closes the session of a machine that went offline", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    remote.machines = [summary("orion", { online: false })];
    syncProviderSessions();
    expect(orion.closed).toBe(true);
    expect(getFleetProviders().machines.orion).toBeUndefined();
  });

  it("marks a machine that does not answer unreachable, and Retry asks again", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.silent = true;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "unreachable");
    orion.silent = false;
    retryMachine("orion");
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
  });
});

describe("updating on another machine", () => {
  it("runs the update on that machine's session and follows its output", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    await updateMachineHarness("orion", "codex");
    expect(orion.updates()).toEqual(["codex"]);
    expect(getFleetProviders().machines.orion?.updating.codex).toBe(true);
    orion.finish("codex");
    const entry = getFleetProviders().machines.orion;
    expect(entry?.updating.codex).toBe(false);
    expect(entry?.output.codex).toEqual(["added 1 package"]);
    expect(entry?.results.codex).toEqual({ ok: true, message: "Updated." });
    // The finished update re-reads the versions.
    await until(() => getFleetProviders().machines.orion?.rows[0]?.installed === "1.1.0");
  });

  it("never asks a session without the admin scope to update", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.allowed = false;
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    expect(getFleetProviders().machines.orion?.canUpdate).toBe(false);
    await updateMachineHarness("orion", "codex");
    await updateAllOnMachine("orion");
    expect(orion.updates()).toEqual([]);
    expect(everywherePlan()).toEqual({ count: 0, machineIds: [] });
  });

  it("shows a refusal from an older daemon that did not say its scope", async () => {
    const orion = new FakeHost([row("codex")]);
    orion.allowed = null;
    orion.refuse = "This device lacks the admin scope.";
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    expect(getFleetProviders().machines.orion?.canUpdate).toBeNull();
    await updateMachineHarness("orion", "codex");
    expect(getFleetProviders().machines.orion?.results.codex).toEqual({
      ok: false,
      message: "This device lacks the admin scope.",
    });
    expect(getFleetProviders().machines.orion?.updating.codex).toBe(false);
  });

  it("updates one machine's harnesses one at a time", async () => {
    const orion = new FakeHost([row("codex"), row("claude_code"), row("opencode", false)]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    const run = updateAllOnMachine("orion");
    await until(() => orion.updates().length === 1);
    expect(orion.updates()).toEqual(["codex"]);
    orion.finish("codex");
    await until(() => orion.updates().length === 2);
    expect(orion.updates()).toEqual(["codex", "claude_code"]);
    orion.finish("claude_code");
    await run;
    expect(getFleetProviders().machines.orion?.updatingAll).toBe(false);
  });

  it("follows an update to its end after the page closed", async () => {
    const orion = new FakeHost([row("codex")]);
    account(null, [[summary("orion"), orion]]);
    release = watchProviders();
    await until(() => getFleetProviders().machines.orion?.phase === "ready");
    await updateMachineHarness("orion", "codex");
    release();
    release = null;
    expect(orion.closed).toBe(false);
    orion.finish("codex");
    expect(orion.closed).toBe(true);
  });
});

describe("Update all harnesses", () => {
  it("updates the connected machine and every other reachable machine together", async () => {
    local.rows = [row("codex")];
    const orion = new FakeHost([row("claude_code")]);
    const vega = new FakeHost([row("opencode")]);
    const viewer = new FakeHost([row("codex")]);
    viewer.allowed = false;
    account("atlas", [
      [summary("atlas"), null],
      [summary("orion"), orion],
      [summary("vega"), vega],
      [summary("viewer"), viewer],
    ]);
    release = watchProviders();
    await until(() =>
      ["orion", "vega", "viewer"].every(
        (id) => getFleetProviders().machines[id]?.phase === "ready",
      ),
    );
    expect(everywherePlan()).toEqual({ count: 3, machineIds: ["atlas", "orion", "vega"] });
    const run = updateEverywhere();
    expect(getFleetProviders().everywhere).toBe(true);
    await until(() => orion.updates().length === 1 && vega.updates().length === 1);
    expect(local.updateAll).toHaveBeenCalledWith(["codex"]);
    expect(viewer.updates()).toEqual([]);
    orion.finish("claude_code");
    vega.finish("opencode");
    await run;
    expect(getFleetProviders().everywhere).toBe(false);
  });

  it("leaves the connected machine out while it is offline", async () => {
    local.rows = [row("codex")];
    local.online = false;
    account("atlas", [[summary("atlas"), null]]);
    expect(everywherePlan()).toEqual({ count: 0, machineIds: [] });
  });
});
