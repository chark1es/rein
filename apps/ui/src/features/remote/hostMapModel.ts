/**
 * What the host map draws (Settings → Hosts & devices, ADR-232): this
 * computer, every other one this device knows, and the WSL distributions
 * inside them, each with how it is reached right now.
 *
 * Pure: it reads the app's and rein-connect's state and decides nothing the
 * stores have not already said. A computer on the account, one added over SSH
 * (ADR-142) and a distribution reached over loopback (ADR-179) all come out as
 * the same kind of node, so the page has one way to draw a host.
 */
import type { HostSummary, MachineColor, MachineHost, MachineSummary, ThreadSummary } from "@/gen";
import { hostSeed } from "@/hooks/use-host-seed";
import { machineSeed } from "@/lib/entities";
import { hostEnabled, machineEnabled, mainHost } from "@/lib/host-switch";
import { isSettled, needsAttention } from "@/lib/inbox";
import { type AppState, connectedMachines } from "@/lib/store/appStore";
import {
  LOCAL_MACHINE,
  type MachineKey,
  machineIdOf,
  scopedHostId,
  wslDistroOf,
} from "@/lib/store/machines";
import { connectionOf, keyForMachine, ownMachineIdOf, presenceOf } from "./machineStatus";
import { machinesOverWsl } from "./machineSync";

/** How this device reaches a host now; the map draws each one its own way. */
export type HostLink =
  | "own"
  | "connected"
  | "connecting"
  | "reachable"
  | "asleep"
  | "offline"
  | "disabled"
  | "removed";

export type HostNode = {
  id: string;
  /** What its face is drawn from: the same seed as everywhere else in rein. */
  seed: string;
  name: string;
  kind: "computer" | "wsl";
  /** The connection it is known under here, or null when it has none. */
  key: MachineKey | null;
  machine: MachineSummary | null;
  /** The host its account-wide switch belongs to (ADR-057), when it has one. */
  switchHost: MachineHost | null;
  link: HostLink;
  transport: string | null;
  latencyMs: number | null;
  lastSeen: string | null;
  /** What its daemon says about it: system and harnesses. */
  host: HostSummary | null;
  /** Its id in the merged thread list. */
  hostId: string | null;
  color: MachineColor | null;
  children: HostNode[];
};

export type HostMapModel = {
  /** This computer, or null on a device with no daemon of its own. */
  hub: HostNode | null;
  away: HostNode[];
};

type Connection = { status: string; latencyMs: number | null; transport: string };

export type HostMapInput = {
  app: AppState;
  machines: readonly MachineSummary[];
  activeId: string | null;
  /** The connection of the machine in use, for one not held under its own key. */
  connection: Connection;
  /** The machine being connected to now. */
  connectingId: string | null;
  removed: ReadonlySet<string>;
  /** Whether this device runs, or was served by, a daemon of its own. */
  ownDaemon: boolean;
};

type Slice = { hosts: Record<string, HostSummary>; localHostId: string | null };

function sliceFor(app: AppState, key: MachineKey): Slice | null {
  if (key === app.focus) return app;
  return app.elsewhere[key] ?? null;
}

/** A host's id as the merged thread list writes it. */
function mergedId(app: AppState, key: MachineKey | null, id: string): string {
  return key === null || key === app.focus ? id : scopedHostId(key, id);
}

function isWsl(host: HostSummary): boolean {
  return host.platform.startsWith("wsl:");
}

/** Up: work can be asked of it from here. */
export function linkUp(link: HostLink): boolean {
  return link === "own" || link === "connected";
}

export function hostMapModel(input: HostMapInput): HostMapModel {
  const { app, machines, activeId, connection, connectingId, removed, ownDaemon } = input;

  // Hosts the daemon in front lists that belong to a computer on the account.
  const claimed = new Map<string, HostSummary>();
  for (const host of Object.values(app.hosts)) {
    const seed = hostSeed(host, machines);
    if (machines.length > 0 && seed !== machineSeed(host.host_id)) claimed.set(seed, host);
  }

  // A distribution reached over loopback that is also on the account is one host.
  const overLoopback = machinesOverWsl(app);

  const linkOf = (key: MachineKey, own: Connection, relayOnline: boolean): HostLink => {
    if (own.status === "online") return key === LOCAL_MACHINE && ownDaemon ? "own" : "connected";
    if (presenceOf(app, key) === "asleep") return "asleep";
    // A degraded link is dialing again (ADR-091). Dialing one rein-connect
    // knows is off is not news: it reads as offline until it answers.
    return own.status === "offline" || !relayOnline ? "offline" : "connecting";
  };

  const child = (
    parent: HostNode,
    id: string,
    name: string,
    host: HostSummary | null,
    switchHost: MachineHost | null,
  ): HostNode => {
    const on = switchHost ? hostEnabled(switchHost) : host ? hostEnabled(host) : true;
    const link: HostLink = !on
      ? "disabled"
      : linkUp(parent.link)
        ? host && !host.online
          ? "offline"
          : "connected"
        : parent.link;
    return {
      id,
      seed: machineSeed(id),
      name,
      kind: "wsl",
      key: null,
      machine: parent.machine,
      switchHost,
      link,
      transport: null,
      latencyMs: link === "connected" ? (host?.latency_ms ?? null) : null,
      lastSeen: null,
      host,
      hostId: host ? mergedId(app, parent.key, host.host_id) : null,
      color: parent.color,
      children: [],
    };
  };

  /** Computers a daemon lists beside its own that no account or connection names. */
  const strays: HostNode[] = [];
  const stray = (host: HostSummary, key: MachineKey | null): HostNode => ({
    id: host.host_id,
    seed: machineSeed(host.host_id),
    name: host.name,
    kind: "computer",
    key: null,
    machine: null,
    switchHost: null,
    link: !hostEnabled(host) ? "disabled" : host.online ? "connected" : "offline",
    transport: host.path,
    latencyMs: host.online ? host.latency_ms : null,
    lastSeen: host.online ? null : host.last_seen,
    host,
    hostId: mergedId(app, key, host.host_id),
    color: null,
    children: [],
  });

  /** The distributions under a computer: the account's, then any only its daemon lists. */
  const withChildren = (node: HostNode): HostNode => {
    const slice = node.key === null ? null : sliceFor(app, node.key);
    const daemonHosts = slice ? Object.values(slice.hosts) : [];
    const main = node.machine ? mainHost(node.machine) : null;
    const taken = new Set<HostSummary>(node.host ? [node.host] : []);
    for (const host of node.machine?.hosts ?? []) {
      if (host.id === main?.id) continue;
      const known =
        daemonHosts.find((candidate) => isWsl(candidate) && candidate.name === host.name) ??
        claimed.get(machineSeed(host.id)) ??
        null;
      if (known) taken.add(known);
      node.children.push(child(node, host.id, host.name, known, host));
    }
    for (const host of daemonHosts) {
      if (taken.has(host)) continue;
      // Another computer's host, listed there.
      if (node.key === app.focus && claimed.get(hostSeed(host, machines)) === host) continue;
      if (!isWsl(host)) {
        strays.push(stray(host, node.key));
        continue;
      }
      node.children.push(child(node, host.host_id, host.name, host, null));
    }
    return node;
  };

  const nodes: HostNode[] = [];
  const covered = new Set<MachineKey>();
  for (const machine of machines) {
    const key = overLoopback.get(machine.id) ?? keyForMachine(app, machine.id);
    covered.add(key);
    const own = connectionOf(app, key);
    const inUse = own ?? (machine.id === activeId ? connection : null);
    const slice = own ? sliceFor(app, key) : null;
    const known =
      (slice?.localHostId ? slice.hosts[slice.localHostId] : undefined) ??
      claimed.get(machineSeed(machine.id)) ??
      null;
    const link: HostLink = !machineEnabled(machine)
      ? "disabled"
      : removed.has(machine.id)
        ? "removed"
        : connectingId === machine.id
          ? "connecting"
          : inUse
            ? linkOf(key, inUse, machine.online)
            : machine.online
              ? "reachable"
              : "offline";
    nodes.push(
      withChildren({
        id: machine.id,
        seed: machineSeed(machine.id),
        name: machine.name,
        kind: wslDistroOf(key) === null ? "computer" : "wsl",
        key: own ? key : null,
        machine,
        switchHost: mainHost(machine),
        link,
        transport: inUse?.transport ?? null,
        latencyMs: linkUp(link) ? (inUse?.latencyMs ?? null) : null,
        lastSeen: linkUp(link) ? null : (machine.last_seen ?? null),
        host: known,
        hostId: known ? mergedId(app, own ? key : null, known.host_id) : null,
        color: app.machines[key]?.color ?? null,
        children: [],
      }),
    );
  }

  // Connected without the account's list naming it: this computer signed out,
  // one added over SSH, a direct pairing, or any of them while rein-connect
  // does not answer.
  for (const key of connectedMachines(app)) {
    if (covered.has(key)) continue;
    const own = connectionOf(app, key);
    const slice = sliceFor(app, key);
    if (!own || !slice) continue;
    const local = slice.localHostId ? (slice.hosts[slice.localHostId] ?? null) : null;
    const name = app.machines[key]?.name || local?.name || wslDistroOf(key);
    // Nothing has said its name yet: its hello is still on the way.
    if (!name) continue;
    const link = local && !hostEnabled(local) ? "disabled" : linkOf(key, own, true);
    const id = machineIdOf(key) ?? (key === LOCAL_MACHINE ? ownMachineIdOf(app) : null);
    // For a moment after a sign-in one computer can be held under two keys.
    if (id !== null && nodes.some((node) => node.id === id)) continue;
    nodes.push(
      withChildren({
        id: id ?? key,
        seed: machineSeed(id ?? local?.host_id ?? key),
        name,
        kind: wslDistroOf(key) === null ? "computer" : "wsl",
        key,
        machine: null,
        switchHost: null,
        link,
        transport: own.transport,
        latencyMs: linkUp(link) ? own.latencyMs : null,
        lastSeen: null,
        host: local,
        hostId: local ? mergedId(app, key, local.host_id) : null,
        color: app.machines[key]?.color ?? null,
        children: [],
      }),
    );
  }

  nodes.push(...strays);

  const hub = ownDaemon ? (nodes.find((node) => node.key === LOCAL_MACHINE) ?? null) : null;
  if (!hub) return { hub, away: nodes };
  const away: HostNode[] = [];
  for (const node of nodes) {
    if (node === hub) continue;
    if (node.kind !== "wsl") {
      away.push(node);
      continue;
    }
    // A distribution on this computer sits inside it, once.
    const same = hub.children.findIndex((entry) => entry.name === node.name);
    const listed = hub.children[same];
    if (!listed) {
      hub.children.push(node);
      continue;
    }
    // The switch and the machine it belongs to must come from the same
    // record. A loopback daemon may have no account entry of its own.
    if (!node.switchHost && listed.switchHost) {
      node.machine = listed.machine;
      node.switchHost = listed.switchHost;
      if (!hostEnabled(listed.switchHost)) node.link = "disabled";
    }
    hub.children[same] = node;
  }
  return { hub, away };
}

/** Every node, a computer before the distributions inside it. */
export function hostMapNodes(model: HostMapModel): HostNode[] {
  return (model.hub ? [model.hub, ...model.away] : model.away).flatMap((node) => [
    node,
    ...node.children,
  ]);
}

/** A host's open threads, the ones that need the person first, then the newest. */
export function hostThreads(
  node: Pick<HostNode, "hostId">,
  threads: Record<string, ThreadSummary>,
  now: number,
): ThreadSummary[] {
  if (node.hostId === null) return [];
  return Object.values(threads)
    .filter(
      (thread) =>
        thread.host === node.hostId &&
        thread.parent_thread_id === null &&
        thread.side_chat_of == null &&
        !isSettled(thread),
    )
    .sort(
      (a, b) =>
        Number(needsAttention(b, now)) - Number(needsAttention(a, now)) ||
        b.last_activity.localeCompare(a.last_activity),
    );
}
