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
import { keptEntries, onKeptTaken, rereadOldEntries, setOnlyOne, splitHost } from "./keptHost";
import { namedComputers, onConnectionReady, proofsOf, reachableOwners } from "./store/appStore";
import { accountMark } from "./store/cache/instance";
import { areOneComputer, keptComputers, type Proofs } from "./store/keptComputers";
import { machineKeyFor } from "./store/machines";

/** One computer, by everything that proves it (`keptComputers.ts`), its owner's name included. */
type Known = { proofs: Proofs; hosts: ReadonlySet<string> };

/** Null while the account has not said which computers it has. */
function knownComputers(): Known[] | null {
  const { phase, machines, linkedMachines, lastSyncAt } = getRemoteState();
  const isSignedIn = phase === "signed_in";
  if (phase === "loading" || phase === "signing_in" || (isSignedIn && lastSyncAt === null)) {
    return null;
  }
  const account = isSignedIn ? [...machines, ...linkedMachines] : [];
  const known: Known[] = [];
  const add = (proofs: Proofs, hosts: readonly string[]) => {
    const same = known.filter((each) => areOneComputer(each.proofs, proofs));
    const all = {
      proofs: [...new Set([...proofs, ...same.flatMap((each) => each.proofs)])],
      hosts: new Set([...hosts, ...same.flatMap((each) => [...each.hosts])]),
    };
    for (const each of same) known.splice(known.indexOf(each), 1);
    known.push(all);
  };
  for (const [owner, { proofs, hosts }] of Object.entries(keptComputers())) {
    add([owner, ...proofs], hosts);
  }
  for (const { proofs, hosts } of namedComputers()) add(proofs, hosts);
  for (const machine of account) {
    const key = machineKeyFor(machine.id);
    add(proofsOf(key) ?? [key], [accountHost(machine)]);
  }
  return known;
}

/** Words that cannot be tied to one computer: the host they are under, and what to call it. */
export type UnsureHost = { host: string; name: string };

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
      found.set(host, { host, name: computer.name || plainName(bare) });
      continue;
    }
    // Nobody here has the name, and somebody signed out on this device since: the
    // words can be another person's. They stay unseen, as they were.
    const isNobodys = !known.some(({ hosts }) => hosts.has(host));
    if (!isNobodys || accountMark() === null) found.set(host, { host, name: plainName(bare) });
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

/** Says which old words are certainly whose (`setOnlyOne`), and tells when that may have changed. */
export function start(): void {
  if (started) return;
  started = true;
  setOnlyOne((host, owner) => {
    const those = knownComputers()?.filter(({ hosts }) => hosts.has(host)) ?? null;
    return those && those.length === 1 && those[0]?.proofs.includes(owner) === true;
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
