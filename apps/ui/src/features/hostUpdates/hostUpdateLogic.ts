/**
 * Updating other machines from this rein (ADR-095), as pure functions: which
 * machines are behind, which of them can be updated from here and why not,
 * the order "Update all" runs in, and how a machine's progress reads. A port
 * of T3 Code's `collectServerUpdateTargets` and its run states.
 */

import type { HostUpdateFailure, HostUpdateStage, SelfUpdate, SelfUpdateBlock } from "@/gen";

/** `major.minor.patch` and an optional pre-release, or `null`. */
function parse(version: string): { core: number[]; pre: string | null } | null {
  const match = /^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+.*)?$/.exec(version.trim());
  if (!match) return null;
  return { core: [Number(match[1]), Number(match[2]), Number(match[3])], pre: match[4] ?? null };
}

/** Semver order of `a` and `b`; versions that do not parse compare equal. */
export function compareVersions(a: string, b: string): number {
  const left = parse(a);
  const right = parse(b);
  if (!left || !right) return 0;
  for (let index = 0; index < 3; index += 1) {
    const delta = (left.core[index] ?? 0) - (right.core[index] ?? 0);
    if (delta !== 0) return Math.sign(delta);
  }
  if (left.pre === right.pre) return 0;
  // A release sorts after its pre-releases.
  if (left.pre === null) return 1;
  if (right.pre === null) return -1;
  return comparePrerelease(left.pre, right.pre);
}

/**
 * Semver's pre-release order: dot-separated identifiers left to right,
 * numeric ones by value and below alphanumeric ones, and a shorter list
 * first when all before it are equal (`rc.9` < `rc.10` < `rc.10.1`).
 */
function comparePrerelease(a: string, b: string): number {
  const left = a.split(".");
  const right = b.split(".");
  for (let index = 0; index < Math.max(left.length, right.length); index += 1) {
    const x = left[index];
    const y = right[index];
    if (x === undefined) return -1;
    if (y === undefined) return 1;
    if (x === y) continue;
    const xNumeric = /^\d+$/.test(x);
    const yNumeric = /^\d+$/.test(y);
    if (xNumeric && yNumeric) return Math.sign(Number(x) - Number(y));
    if (xNumeric) return -1;
    if (yNumeric) return 1;
    return x < y ? -1 : 1;
  }
  return 0;
}

/** Whether a machine on `hostVersion` runs an older rein than `target`. */
export function isBehind(hostVersion: string | null, target: string | null): boolean {
  if (!hostVersion || !target) return false;
  return compareVersions(hostVersion, target) < 0;
}

/**
 * The version other machines should reach: the newest of this app's own
 * version and the releases it knows of (a desktop app's offered or
 * downloaded update).
 */
export function fleetTargetVersion(
  appVersion: string,
  known: ReadonlyArray<string | null | undefined>,
): string {
  let target = appVersion;
  for (const version of known) {
    if (version && compareVersions(version, target) > 0) target = version;
  }
  return target;
}

/**
 * The version one machine should reach (ADR-138): the newest of this app's
 * target and the release the machine's own update feed offers, as its daemon
 * said in `hello`. A phone whose store build lags still offers a desktop the
 * newest release; an older daemon that says nothing keeps `appTarget`.
 */
export function machineTarget(machine: Pick<FleetMachine, "probe">, appTarget: string): string {
  return fleetTargetVersion(appTarget, [machine.probe?.selfUpdate?.available_version]);
}

/**
 * Whether a machine runs an older rein than its own target. This app's own
 * machine is never "behind" here: it updates with the app.
 */
export function machineBehind(machine: FleetMachine, appTarget: string): boolean {
  return (
    !machine.hostedByThisApp &&
    isBehind(machine.probe?.version ?? null, machineTarget(machine, appTarget))
  );
}

/** What this app knows about one machine on the account. */
export type FleetMachine = {
  machineId: string;
  name: string;
  /** The relay lists it online. */
  online: boolean;
  /** Its main host is switched off for the account. */
  turnedOff: boolean;
  /**
   * It was removed on this device (`removedMachines.ts`): this device stops
   * connecting to it until Add back, so nothing here updates it.
   */
  removed: boolean;
  /**
   * This device may open a session to it (it compared the machine's code);
   * `true` while that is not known.
   */
  paired: boolean;
  /** This app's own machine: its update is this app's update. */
  hostedByThisApp: boolean;
  /**
   * This desktop app's daemon has not said in this page which machine it
   * is, so any machine may be its own: none is updated from here until it
   * does.
   */
  thisAppUnknown: boolean;
  /** What its daemon said in `hello`; `null` until a probe answered. */
  probe: { version: string; selfUpdate: SelfUpdate | null } | null;
  /** A probe was tried and could not connect. */
  unreachable: boolean;
  /** An update of it runs from this app now. */
  running: boolean;
};

/** One version on the line of versions, or the oldest few folded into one. */
export type VersionStop = {
  from: string;
  to: string;
  /** Nothing on the line is newer. */
  newest: boolean;
  machines: FleetMachine[];
};

/** More versions than this and the oldest share one stop. */
const STOPS = 4;

/**
 * The fleet by version, oldest first, ending at the newest version any of
 * them runs or should reach. Machines whose version nobody has said yet are
 * `unheard`; one removed on this device, or switched off, is in neither.
 */
export function versionStops(
  machines: ReadonlyArray<FleetMachine>,
  target: string,
): { stops: VersionStop[]; unheard: FleetMachine[] } {
  const shown = machines.filter((machine) => !machine.removed && !machine.turnedOff);
  const heard = shown.filter((machine) => machine.probe !== null);
  const unheard = shown.filter((machine) => machine.probe === null);
  if (heard.length === 0) return { stops: [], unheard };
  const by = new Map<string, FleetMachine[]>();
  for (const machine of heard) {
    const version = machine.probe?.version ?? "";
    by.set(version, [...(by.get(version) ?? []), machine]);
  }
  const goal = fleetTargetVersion(
    target,
    heard.map((machine) => machine.probe?.selfUpdate?.available_version),
  );
  if (![...by.keys()].some((version) => compareVersions(version, goal) >= 0)) by.set(goal, []);
  const order = [...by.keys()].sort(compareVersions);
  const last = order[order.length - 1];
  const stops = order.map((version) => ({
    from: version,
    to: version,
    newest: version === last,
    machines: by.get(version) ?? [],
  }));
  const extra = stops.length - STOPS;
  if (extra > 0) {
    const old = stops.splice(0, extra + 1);
    stops.unshift({
      from: (old[0] as VersionStop).from,
      to: (old[old.length - 1] as VersionStop).to,
      newest: false,
      machines: old.flatMap((stop) => stop.machines),
    });
  }
  return { stops, unheard };
}

/** Why a machine is not updated from here. */
export type SkipReason =
  | "removed"
  | "offline"
  | "turnedOff"
  | "loading"
  | "noPermission"
  | "alreadyUpdating"
  | "onThatMachine"
  | "olderDaemon"
  | "desktopApp"
  | "devBuild"
  | "didNotApply";

export type UpdateTarget = { machineId: string; name: string; fromVersion: string };
export type SkippedMachine = { machineId: string; name: string; reason: SkipReason };

function blockedReason(blocked: SelfUpdateBlock | null | undefined): SkipReason {
  switch (blocked) {
    case "dev_build":
      return "devBuild";
    // Only a daemon older than ADR-161 says these: a newer one restarts
    // itself in place. It updates from here once it was updated there.
    case "no_service":
    case "service_no_restart":
      return "olderDaemon";
    // The bundled daemon of a desktop app that did not start it: the app
    // updates its own bundle (ADR-095, ADR-161).
    case "desktop_not_attached":
      return "desktopApp";
    default:
      return "onThatMachine";
  }
}

/**
 * Splits machines into those "Update all" updates and those it skips with a
 * reason. A machine that already runs its target (or newer), and this app's
 * own machine (it updates with the app, last), are neither. `target` is this
 * app's; each machine is held to [`machineTarget`].
 */
export function collectUpdateTargets(
  machines: ReadonlyArray<FleetMachine>,
  target: string,
): { targets: UpdateTarget[]; skipped: SkippedMachine[] } {
  const targets: UpdateTarget[] = [];
  const skipped: SkippedMachine[] = [];
  for (const machine of machines) {
    if (machine.hostedByThisApp) continue;
    const version = machine.probe?.version ?? null;
    if (version !== null && !isBehind(version, machineTarget(machine, target))) continue;
    const skip = (reason: SkipReason) =>
      skipped.push({ machineId: machine.machineId, name: machine.name, reason });
    const reason = skipReason(machine, target);
    if (reason !== null) {
      skip(reason);
      continue;
    }
    targets.push({ machineId: machine.machineId, name: machine.name, fromVersion: version ?? "" });
  }
  return { targets, skipped };
}

/**
 * The machines whose version is on its way: asked now, or not asked yet, which
 * they are as soon as the page has drawn. Nothing is said of them that their
 * answer would take back a moment later, moving what stands below (ADR-299).
 */
export function aboutToAnswer(
  skipped: ReadonlyArray<SkippedMachine>,
  probing: Readonly<Record<string, unknown>>,
  probed: Readonly<Record<string, unknown>>,
): Set<string> {
  return new Set(
    skipped
      .filter(
        ({ machineId, reason }) =>
          reason === "loading" && (machineId in probing || !(machineId in probed)),
      )
      .map(({ machineId }) => machineId),
  );
}

/**
 * Why one machine cannot be updated from here now to its target (this app's
 * `target` or the newer release the machine offers), or `null` when it can.
 */
export function skipReason(machine: FleetMachine, target: string): SkipReason | null {
  // Before any probe it has: one cached from before the removal does not
  // make it a target.
  if (machine.removed) return "removed";
  if (machine.turnedOff) return "turnedOff";
  if (machine.running) return "alreadyUpdating";
  if (!machine.online) return "offline";
  if (machine.thisAppUnknown) return "loading";
  if (!machine.paired) return "noPermission";
  if (machine.unreachable) return "offline";
  const probe = machine.probe;
  if (probe === null) return "loading";
  const selfUpdate = probe.selfUpdate;
  // Older than remote updates (ADR-095).
  if (selfUpdate === null) return "olderDaemon";
  if (!selfUpdate.allowed) return "noPermission";
  if (selfUpdate.busy) return "alreadyUpdating";
  if (selfUpdate.method === "none") return blockedReason(selfUpdate.blocked);
  // Installing it again would restart the machine without updating it
  // (T3 Code's `offersNotAppliedVersion`); someone retries it there.
  const notApplied = selfUpdate.not_applied_version;
  if (
    notApplied &&
    parse(notApplied) !== null &&
    compareVersions(notApplied, machineTarget(machine, target)) === 0
  ) {
    return "didNotApply";
  }
  return null;
}

/** Where one machine's update is, as this app follows it. */
export type HostRun =
  | { kind: "checking" }
  | { kind: "downloading"; percent: number | null }
  | { kind: "installing"; version: string }
  | { kind: "restarting"; version: string }
  | { kind: "updated"; version: string }
  | { kind: "upToDate" }
  | { kind: "failed"; failure: RunFailure };

/** Why a machine's update stopped, as the row words it. */
export type RunFailure =
  | { kind: "daemon"; failure: HostUpdateFailure; detail: string | null }
  | { kind: "unreachable" }
  | { kind: "didNotComeBack" }
  /** It came back on another version than the one prepared. */
  | { kind: "stillOld"; version: string }
  | { kind: "cancelled" };

/** The run state after a progress frame, or `null` when it changes nothing. */
export function runFromStage(stage: HostUpdateStage): HostRun | null {
  switch (stage.stage) {
    case "checking":
      return { kind: "checking" };
    case "downloading":
      return { kind: "downloading", percent: stage.percent };
    case "installing":
      return { kind: "installing", version: stage.target_version };
    case "restarting":
      return { kind: "restarting", version: stage.target_version };
    case "up_to_date":
      return { kind: "upToDate" };
    case "failed":
      return {
        kind: "failed",
        failure: { kind: "daemon", failure: stage.failure, detail: stage.detail },
      };
    case "cancelled":
      return { kind: "failed", failure: { kind: "cancelled" } };
    case "ready_to_install":
      // The commit follows at once; installing says it.
      return null;
  }
}

/**
 * The proof: after the restart the machine answers again, on exactly the
 * version it prepared and the person agreed to. Any other version (its old
 * one, or one installed some other way meanwhile) is not this update.
 */
export function proveRestart(reconnectedVersion: string, target: string): HostRun {
  return compareVersions(reconnectedVersion, target) === 0 && parse(reconnectedVersion) !== null
    ? { kind: "updated", version: reconnectedVersion }
    : { kind: "failed", failure: { kind: "stillOld", version: reconnectedVersion } };
}

/** Whether a run is still going. */
export function runActive(run: HostRun | undefined): boolean {
  return (
    run !== undefined &&
    (run.kind === "checking" ||
      run.kind === "downloading" ||
      run.kind === "installing" ||
      run.kind === "restarting")
  );
}

/**
 * The machines whose running turns the person must agree to stop, with
 * their counts; empty when nothing runs. `null` counts (unknown) ask too.
 */
export function machinesToConfirm<T extends { running: number | null }>(
  counts: ReadonlyArray<T>,
): T[] {
  return counts.filter((entry) => entry.running === null || entry.running > 0);
}

/**
 * Whether the update question is only telling the person the running turns
 * pause: every machine it names continues them after its restart (ADR-117).
 */
export function turnsContinue(machines: ReadonlyArray<{ continues?: boolean }>): boolean {
  return machines.length > 0 && machines.every((machine) => machine.continues === true);
}
