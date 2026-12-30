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
import { onAccountTeardown } from "@/features/remote/accountTeardown";
import { getRemoteState, remoteStore } from "@/features/remote/remoteStore";
import { accountHost } from "./accountHost";
import {
  hasAnyAfter,
  keptEntries,
  oldEntries,
  onKeptTaken,
  rereadOldEntries,
  setOldOwner,
  splitHost,
} from "./keptHost";
import { namedComputers, onConnectionReady, proofsOf, reachableOwners } from "./store/appStore";
import { accountMark, hereSince, signedOutElsewhere } from "./store/cache/instance";
import {
  areOneComputer,
  isOfDevice,
  keptComputers,
  type Proofs,
  rememberComputer,
} from "./store/keptComputers";
import { machineIdOf, machineKeyFor } from "./store/machines";

/**
 * One computer, by everything that proves it (`keptComputers.ts`), its owner's name
 * included. `isPast`: it was reached through an account, and not since the last
 * sign-out on this device.
 */
type Known = { proofs: Proofs; hosts: ReadonlySet<string>; isPast: boolean };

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
    add(all, hosts, !isOfDevice(all) && after !== accountMark());
  }
  for (const { proofs, hosts } of namedComputers()) add(proofs, hosts);
  for (const machine of account) {
    const key = machineKeyFor(machine.id);
    add(proofsOf(key) ?? [key], [accountHost(machine)]);
  }
  return known;
}

/**
 * The account is about to leave this device, and its list with it. A computer on it that
 * has the name of old words can be the one they are for, also one that was not reached
 * since this build came. So it is remembered, and this device's own of that name is not
 * the only one afterwards.
 */
function rememberListed(): void {
  // Another window signed out before: what is stored is no longer this account's to note.
  if (signedOutElsewhere()) return;
  // This device's own computer may be on the list too, which it says once it answers.
  const isOwnUnknown = namedComputers().some(
    ({ key, hosts }) => machineIdOf(key) === null && hosts.length === 0,
  );
  const known = knownComputers();
  const { phase, machines, linkedMachines } = getRemoteState();
  if (known === null || isOwnUnknown || phase !== "signed_in") return;
  const old = new Set(oldEntries().map(({ host }) => host));
  for (const machine of [...machines, ...linkedMachines]) {
    const [key, host] = [machineKeyFor(machine.id), accountHost(machine)];
    const computer = known.find(({ proofs }) => proofs.includes(key));
    if (!old.has(host) || !computer || isOfDevice(computer.proofs)) continue;
    const about = { way: key, name: machine.name, hosts: [host], after: accountMark() };
    rememberComputer(proofsOf(key) ?? [key], about);
  }
}

/** Words that cannot be tied to one computer: the host they are under, and what to call it. */
export type UnsureHost = {
  host: string;
  name: string;
  /** Only what was written after this is offered, entry by entry; the rest can be another person's. */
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
    // another person's, also where the account of now, or this device itself, has a
    // computer of that name. A box of this device's own still takes over what is its own.
    const since = hereSince() ?? 0;
    const isAnyLater = oldEntries().some(
      (entry) => entry.host === host && hasAnyAfter(entry, since),
    );
    if (isAnyLater) found.set(host, { host, name: plainName(bare), since });
  }
  return [...found.values()];
}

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
    const left = hereSince();
    const isBefore = left !== null && (at === null || at <= left);
    const those = isBefore ? known : known.filter(({ isPast }) => !isPast);
    const [only] = those;
    if (!only || those.length > 1 || !only.proofs.includes(owner)) return false;
    return !isBefore || isOfDevice(only.proofs);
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
  onAccountTeardown(rememberListed);
}
