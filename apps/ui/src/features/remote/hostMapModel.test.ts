import { describe, expect, it } from "vitest";
import type { HostSummary, MachineHost, MachineSummary, ThreadSummary } from "@/gen";
import { type AppState, emptySlice, getState, type MachineSlice } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineInfo, type MachineKey } from "@/lib/store/machines";
import {
  type HostMapInput,
  type HostNode,
  hostMapModel,
  hostMapNodes,
  hostThreads,
} from "./hostMapModel";

function host(id: string, name: string, over: Partial<HostSummary> = {}): HostSummary {
  return {
    host_id: id,
    name,
    platform: "linux",
    online: true,
    last_seen: "",
    harnesses: ["codex"],
    latency_ms: null,
    path: null,
    enabled: true,
    ...over,
  };
}

function machine(id: string, name: string, over: Partial<MachineSummary> = {}): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: "2026-12-23T10:00:00Z",
    daemon_device_id: `d-${id}`,
    hosts: [{ id: `h-${id}`, name, kind: "host", distro: null, enabled: true }],
    addresses: [],
    ...over,
  } as MachineSummary;
}

function wsl(id: string, name: string, enabled = true): MachineHost {
  return { id, name, kind: "wsl", distro: name, enabled };
}

function online(ms = 12, transport = "direct"): AppState["connection"] {
  return { ...getState().connection, status: "online", latencyMs: ms, transport };
}

function slice(over: Partial<MachineSlice>): MachineSlice {
  return { ...emptySlice(), ...over };
}

function info(key: MachineKey, name: string, over: Partial<MachineInfo> = {}): MachineInfo {
  return { key, name, kind: "account", machineId: null, alwaysOn: null, ...over };
}

/** This desktop on `atlas`, with a distribution its daemon lists. */
function desktop(over: Partial<AppState> = {}): AppState {
  return {
    ...getState(),
    focus: LOCAL_MACHINE,
    elsewhere: {},
    machines: { [LOCAL_MACHINE]: info(LOCAL_MACHINE, "atlas", { color: "teal" }) },
    connection: online(),
    localHostId: "atlas-daemon",
    daemonMachineId: "atlas",
    hosts: {
      "atlas-daemon": host("atlas-daemon", "atlas"),
      "atlas-wsl": host("atlas-wsl", "Ubuntu", { platform: "wsl:Ubuntu", latency_ms: 18 }),
    },
    ...over,
  } as AppState;
}

function build(over: Partial<HostMapInput> = {}) {
  const app = over.app ?? desktop();
  return hostMapModel({
    app,
    machines: [],
    activeId: null,
    connection: app.connection,
    connectingId: null,
    removed: new Set(),
    ownDaemon: true,
    ...over,
  });
}

const ATLAS = machine("atlas", "atlas", {
  hosts: [
    { id: "h-atlas", name: "atlas", kind: "host", distro: null, enabled: true },
    wsl("h-ubuntu", "Ubuntu"),
  ],
});

function named(nodes: HostNode[], name: string): HostNode {
  const node = nodes.find((entry) => entry.name === name);
  if (!node) throw new Error(`no ${name}`);
  return node;
}

describe("the host map's model", () => {
  it("puts this computer in the middle with its distributions inside it, once", () => {
    const model = build({ machines: [ATLAS, machine("orion", "orion")] });
    expect(model.hub).toMatchObject({ id: "atlas", link: "own", latencyMs: 12, color: "teal" });
    expect(model.hub?.children).toHaveLength(1);
    expect(model.hub?.children[0]).toMatchObject({
      name: "Ubuntu",
      link: "connected",
      latencyMs: 18,
      color: "teal",
      switchHost: { id: "h-ubuntu" },
    });
    expect(model.away.map((node) => [node.name, node.link])).toEqual([["orion", "reachable"]]);
  });

  it("shows this computer with no account at all", () => {
    const model = build();
    expect(model.hub).toMatchObject({
      name: "atlas",
      link: "own",
      switchHost: null,
      machine: null,
    });
    expect(model.hub?.children.map((node) => node.name)).toEqual(["Ubuntu"]);
    expect(model.away).toEqual([]);
  });

  it("has no hub on a device without a daemon, which lists every computer", () => {
    const app = desktop({ focus: "machine:atlas", machines: {} });
    const model = build({ app, machines: [ATLAS], ownDaemon: false });
    expect(model.hub).toBeNull();
    expect(model.away.map((node) => [node.name, node.link])).toEqual([["atlas", "connected"]]);
  });

  it("tells every way a computer can be apart", () => {
    const dialing = { ...online(), status: "connecting" as const };
    const down = { ...online(), status: "offline" as const };
    const app = desktop({
      elsewhere: {
        "machine:up": slice({ connection: online(42, "relay") }),
        "machine:dialing": slice({ connection: dialing }),
        "machine:redialing": slice({ connection: dialing }),
        "machine:down": slice({ connection: down }),
        "machine:laptop": slice({ connection: down }),
      },
      machines: { "machine:laptop": info("machine:laptop", "laptop", { alwaysOn: false }) },
    });
    const off: MachineHost = {
      id: "h-off",
      name: "off",
      kind: "host",
      distro: null,
      enabled: false,
    };
    const { away } = build({
      app,
      machines: [
        machine("up", "up"),
        machine("dialing", "dialing"),
        machine("redialing", "redialing", { online: false }),
        machine("down", "down", { online: false }),
        machine("laptop", "laptop", { online: false }),
        machine("idle", "idle"),
        machine("gone", "gone", { online: false }),
        machine("asked", "asked"),
        machine("left", "left"),
        machine("off", "off", { hosts: [off] }),
      ],
      connectingId: "asked",
      removed: new Set(["left"]),
    });
    expect(Object.fromEntries(away.map((node) => [node.name, node.link]))).toEqual({
      up: "connected",
      dialing: "connecting",
      // rein-connect knows it is off, so each new dial is not news.
      redialing: "offline",
      down: "offline",
      laptop: "asleep",
      idle: "reachable",
      gone: "offline",
      asked: "connecting",
      left: "removed",
      off: "disabled",
    });
    expect(named(away, "up")).toMatchObject({ transport: "relay", latencyMs: 42, lastSeen: null });
    expect(named(away, "gone").lastSeen).toBe("2026-12-23T10:00:00Z");
  });

  it("does not claim a distribution is up while its computer is not", () => {
    const { away } = build({
      machines: [
        machine("orion", "orion", {
          online: false,
          hosts: [
            { id: "h-orion", name: "orion", kind: "host", distro: null, enabled: true },
            wsl("h-deb", "Debian"),
            wsl("h-arch", "Arch", false),
          ],
        }),
      ],
    });
    const inside = named(away, "orion").children;
    expect(inside.map((node) => [node.name, node.link])).toEqual([
      ["Debian", "offline"],
      ["Arch", "disabled"],
    ]);
  });

  it("lists computers connected without the account: over SSH, and over WSL loopback", () => {
    const app = desktop({
      hosts: { "atlas-daemon": host("atlas-daemon", "atlas") },
      elsewhere: {
        "ssh:1": slice({
          connection: online(30),
          localHostId: "forge-daemon",
          hosts: { "forge-daemon": host("forge-daemon", "forge") },
        }),
        "wsl:Debian": slice({
          connection: online(1),
          localHostId: "deb-daemon",
          daemonMachineId: "deb",
          hosts: { "deb-daemon": host("deb-daemon", "Debian", { platform: "wsl:Debian" }) },
        }),
      },
      machines: {
        [LOCAL_MACHINE]: info(LOCAL_MACHINE, "atlas"),
        "ssh:1": info("ssh:1", "forge", { kind: "ssh" }),
      },
    });
    // The distribution signed in to the account on its own is still one host.
    const model = build({ app, machines: [ATLAS, machine("deb", "Debian")] });
    expect(model.away.map((node) => [node.name, node.key])).toEqual([["forge", "ssh:1"]]);
    expect(model.hub?.children.map((node) => [node.name, node.key])).toEqual([
      ["Ubuntu", null],
      ["Debian", "wsl:Debian"],
    ]);
  });

  it("keeps the account switch and its owner when a distro also answers over loopback", () => {
    const app = desktop({
      elsewhere: {
        "wsl:Ubuntu": slice({
          connection: online(1),
          localHostId: "ubuntu-local",
          hosts: { "ubuntu-local": host("ubuntu-local", "Ubuntu") },
        }),
      },
    });
    const atlas = {
      ...ATLAS,
      hosts: [...ATLAS.hosts.slice(0, 1), wsl("h-ubuntu", "Ubuntu", false)],
    };
    const model = build({ app, machines: [atlas] });
    expect(model.hub?.children).toHaveLength(1);
    expect(model.hub?.children[0]).toMatchObject({
      key: "wsl:Ubuntu",
      machine: { id: "atlas" },
      switchHost: { id: "h-ubuntu", enabled: false },
      link: "disabled",
    });
  });

  it("draws a computer only the daemon lists as a computer, not as a distribution", () => {
    const app = desktop();
    app.hosts = {
      ...app.hosts,
      far: host("far", "far", { path: "relay", latency_ms: 42 }),
      dark: host("dark", "dark", { online: false, last_seen: "2026-12-23T10:00:00Z" }),
    };
    const model = build({ app });
    expect(model.hub?.children.map((node) => node.name)).toEqual(["Ubuntu"]);
    expect(model.away.map((node) => [node.name, node.kind, node.link, node.latencyMs])).toEqual([
      ["far", "computer", "connected", 42],
      ["dark", "computer", "offline", null],
    ]);
  });

  it("never draws one computer twice while it is held under two keys", () => {
    const app = desktop({ elsewhere: { "machine:atlas": slice({ connection: online() }) } });
    const ids = hostMapNodes(build({ app, machines: [ATLAS] })).map((node) => node.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("lists a host's own open threads, the ones that need the person first", () => {
    const thread = (id: string, over: Partial<ThreadSummary>): ThreadSummary =>
      ({
        thread_id: id,
        title: id,
        host: "atlas-daemon",
        parent_thread_id: null,
        section: "active",
        settled_override: null,
        agent_state: "idle",
        needs_attention: false,
        last_activity: "2026-12-23T10:00:00Z",
        ...over,
      }) as ThreadSummary;
    const threads = [
      thread("old", {}),
      thread("new", { last_activity: "2026-12-23T12:00:00Z" }),
      thread("asks", { agent_state: "awaiting_approval" }),
      thread("settled", { settled_override: "settled" }),
      thread("child", { parent_thread_id: "old" }),
      thread("side", { side_chat_of: "old" }),
      thread("elsewhere", { host: "orion" }),
    ];
    const hub = build({ machines: [ATLAS] }).hub as HostNode;
    const byId = Object.fromEntries(threads.map((entry) => [entry.thread_id, entry]));
    expect(hostThreads(hub, byId, Date.now()).map((entry) => entry.thread_id)).toEqual([
      "asks",
      "new",
      "old",
    ]);
    expect(hostThreads({ hostId: null }, byId, Date.now())).toEqual([]);
  });
});
