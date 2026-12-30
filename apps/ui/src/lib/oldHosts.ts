/**
 * Words an older build kept under a host's name alone (ADR-323).
 *
 * They stay where they are and are offered (`unsureHosts`). A thread's id says by
 * itself whose its words are, so its composer takes them over. For the next thread
 * in a folder that is certain only when one computer that this device knows has the
 * name, which is what this module finds out.
 *
 * Loaded only while there is something old, or a computer that gave way to
 * another one at its address.
 */
import { getRemoteState, remoteStore } from "@/features/remote/remoteStore";
import { accountHost } from "./accountHost";
import {
  type KeptSlot,
  keptEntries,
  oldEntries,
  onKeptTaken,
  rereadOldEntries,
  setOldOwner,
  splitHost,
  writtenAt,
} from "./keptHost";
import { namedComputers, onConnectionReady, proofsOf, reachableOwners } from "./store/appStore";
import { accountMark, signedOutAt } from "./store/cache/instance";
import { areOneComputer, keptComputers, type Proofs } from "./store/keptComputers";
import { machineKeyFor } from "./store/machines";

/**
 * One computer, by everything that proves it (`keptComputers.ts`), its owner's name
 * included. `isPast`: it was reached through an account, and not since the last
 * sign-out on this device.
 */
type Known = { proofs: Proofs; hosts: ReadonlySet<string>; isPast: boolean };

/** Whether it is this device's own, whoever is signed in: paired, added, or the daemon here. */
const isOfDevice = ({ proofs }: Pick<Known, "proofs">): boolean =>
  proofs.some((proof) => !/^(machine|key):/.test(proof));

/** Null while the account has not said which computers it has. */
function knownComputers(): Known[] | null {
  const { phase, machines, linkedMachines, lastSyncAt } = getRemoteState();
  const isSignedIn = phase === "signed_in";
  if (phase === "loading" || phase === "signing_in" || (isSignedIn && lastSyncAt === null)) {
    return null;
  }
  const account = isSignedIn ? [...machines, ...linkedMachines] : [];
  const known: Known[] = [];
  const add = (proofs: Proofs, hosts: readonly string[], isPast = false) => {
    const same = known.filter((each) => areOneComputer(each.proofs, proofs));
    const all = {
      proofs: [...new Set([...proofs, ...same.flatMap((each) => each.proofs)])],
      hosts: new Set([...hosts, ...same.flatMap((each) => [...each.hosts])]),
      isPast: isPast && same.every((each) => each.isPast),
    };
    for (const each of same) known.splice(known.indexOf(each), 1);
    known.push(all);
  };
  for (const [owner, { proofs, hosts, after = null }] of Object.entries(keptComputers())) {
    const all = [owner, ...proofs];
    add(all, hosts, !isOfDevice({ proofs: all }) && after !== accountMark());
  }
  for (const { proofs, hosts } of namedComputers()) add(proofs, hosts);
  for (const machine of account) {
    const key = machineKeyFor(machine.id);
    add(proofsOf(key) ?? [key], [accountHost(machine)]);
  }
  return known;
}

/** Words that cannot be tied to one computer: the host they are under, and what to call it. */
export type UnsureHost = {
  host: string;
  name: string;
  /** Only what was written after this is offered; the rest can be another person's. */
  since: number;
};

/** `host_my_mac` as a person knows it, where no computer says its name. */
const plainName = (host: string): string => host.replace(/^host_(wsl_)?/, "").replaceAll("_", " ");

/**
 * The hosts whose words are to be offered: all that is still where an older build
 * kept it, also what a box takes over once it opens (`takeOldDraft`), and what is
 * kept for a computer that another one gave way to.
 */
export function unsureHosts(): UnsureHost[] {
  const known = knownComputers();
  if (known === null) return [];
  const reachable = new Set(reachableOwners());
  const computers = keptComputers();
  const found = new Map<string, UnsureHost>();
  for (const { host } of keptEntries()) {
    const { host: bare, owner } = splitHost(host);
    if (found.has(host)) continue;
    if (owner !== null) {
      // Another computer answers where this one did, or the connection is gone that
      // alone knew it.
      const computer = computers[owner];
      if (reachable.has(owner) || computer?.replaced !== true) continue;
      found.set(host, { host, name: computer.name || plainName(bare), since: 0 });
      continue;
    }
    // Somebody signed out on this device since: what was written before that can be
    // another person's, also where the account of now has a computer of that name.
    // Only one that is this device's own is there for whoever uses it.
    const isDevices = known.some((each) => each.hosts.has(host) && isOfDevice(each));
    const since = isDevices ? 0 : (signedOutAt() ?? 0);
    const isAnyLater = oldEntries().some((entry) => entry.host === host && isOffered(entry, since));
    if (isAnyLater) found.set(host, { host, name: plainName(bare), since });
  }
  return [...found.values()];
}

/** Whether an old entry is one of those that {@link UnsureHost.since} lets in. */
export const isOffered = (slot: KeptSlot, since: number): boolean =>
  since === 0 || (writtenAt(slot) ?? 0) > since;

const listeners = new Set<() => void>();

/** Told when the answer of {@link unsureHosts} may be another one. */
export function onUnsureHosts(listener: () => void): () => void {
  start();
  listeners.add(listener);
  return () => listeners.delete(listener);
}

let started = false;

/** Says which old words are certainly whose (`setOldOwner`), and tells when that may have changed. */
export function start(): void {
  if (started) return;
  started = true;
  setOldOwner((host, owner, at) => {
    const known = knownComputers()?.filter(({ hosts }) => hosts.has(host));
    if (!known) return null;
    // Written before a sign-out here, it can be for a computer of the account that
    // left, so all count, and an account's own is never certain. After it, only those
    // that were there since.
    const left = signedOutAt();
    const isBefore = left !== null && (at === null || at <= left);
    const those = isBefore ? known : known.filter(({ isPast }) => !isPast);
    const [only] = those;
    if (!only || those.length > 1 || !only.proofs.includes(owner)) return false;
    return !isBefore || isOfDevice(only);
  });
  let isDue = false;
  const soon = () => {
    if (isDue) return;
    isDue = true;
    setTimeout(() => {
      isDue = false;
      rereadOldEntries();
      for (const listener of [...listeners]) listener();
    }, 250);
  };
  onConnectionReady(soon);
  remoteStore.subscribe(soon);
  onKeptTaken(soon);
}
