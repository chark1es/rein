/**
 * Words an older build kept under a host's name alone (ADR-323).
 *
 * They are moved as soon as it is certain whose they are. A thread's id says so
 * by itself (`threadPlace`). For everything else, only one computer that this
 * device knows may have the name, and one that answers. What nobody can be named
 * for, and what found other words in its place, is never guessed: `unsureHosts`
 * says what to offer.
 *
 * Loaded only while there is something old, or a computer that gave way to
 * another one at its address.
 */
import { tellSlots } from "@/features/drafts/changes";
import { getRemoteState, remoteStore } from "@/features/remote/remoteStore";
import { accountHost } from "./accountHost";
import {
  type KeptKey,
  keptEntries,
  moveOldTo,
  oldEntries,
  rereadOldEntries,
  setOnlyOne,
  splitHost,
  threadPlace,
} from "./keptHost";
import { namedComputers, onConnectionReady, reachableOwners, store } from "./store/appStore";
import { accountMark } from "./store/cache/instance";
import { keptComputers } from "./store/keptComputers";
import { machineKeyFor } from "./store/machines";

/** One computer, by every name that is known to be its own. */
type Known = { names: Set<string>; hosts: Set<string> };

/** Null while the account has not said which computers it has. */
function knownComputers(): Known[] | null {
  const { phase, machines, linkedMachines, lastSyncAt } = getRemoteState();
  const isSignedIn = phase === "signed_in";
  if (phase === "loading" || phase === "signing_in" || (isSignedIn && lastSyncAt === null)) {
    return null;
  }
  const account = isSignedIn ? [...machines, ...linkedMachines] : [];
  const known: Known[] = [];
  const add = (names: readonly string[], hosts: readonly string[]) => {
    const same = known.filter((each) => names.some((name) => each.names.has(name)));
    const all = {
      names: new Set([...names, ...same.flatMap((each) => [...each.names])]),
      hosts: new Set([...hosts, ...same.flatMap((each) => [...each.hosts])]),
    };
    for (const each of same) known.splice(known.indexOf(each), 1);
    known.push(all);
  };
  for (const [owner, { pinned, hosts }] of Object.entries(keptComputers())) {
    add([owner, ...pinned], hosts);
  }
  for (const { names, hosts } of namedComputers()) add(names, hosts);
  for (const machine of account) add([machineKeyFor(machine.id)], [accountHost(machine)]);
  return known;
}

/** The computers that go by a host name; null while not all are known. */
function named(host: string): Known[] | null {
  return knownComputers()?.filter(({ hosts }) => hosts.has(host)) ?? null;
}

/** Moves what can be. */
function moveOld(): void {
  const slots = new Map<string, KeptKey>();
  for (const entry of oldEntries()) {
    if (entry.scope === "thread") threadPlace(entry.host, entry.target);
    else slots.set(`${entry.host}\u0000${entry.target}`, entry);
  }
  rereadOldEntries();
  const connected = namedComputers();
  for (const host of new Set(oldEntries().map((entry) => entry.host))) {
    const only = named(host);
    if (only?.length !== 1) continue;
    const here = connected.find(
      ({ owner, hosts }) => owner !== null && only[0]?.names.has(owner) && hosts.includes(host),
    );
    if (!here) continue;
    // Threads as well that no list names, such as an archived one.
    const to = here.owner === null ? null : moveOldTo(host, here.owner);
    if (to === null) continue;
    // A box that is open on the folder shows what came into it.
    for (const slot of slots.values()) {
      if (slot.host === host && slot.scope === "new-thread") {
        tellSlots({ scope: "new-thread", host: to, target: slot.target }, "put");
      }
    }
  }
}

/** Words that cannot be tied to one computer: the host they are under, and what to call it. */
export type UnsureHost = { host: string; name: string };

/** `host_my_mac` as a person knows it, where no computer says its name. */
const plainName = (host: string): string => host.replace(/^host_(wsl_)?/, "").replaceAll("_", " ");

/**
 * The hosts whose words are to be offered. None of a single computer that has
 * only not answered yet: its words are moved once it does.
 */
export function unsureHosts(): UnsureHost[] {
  const known = knownComputers();
  if (known === null) return [];
  const reachable = new Set(reachableOwners());
  const computers = keptComputers();
  const found = new Map<string, UnsureHost>();
  // A thread that is about to be listed says by itself whose words those are.
  const isListing = store.getState().loadingThreads;
  for (const { host } of keptEntries()) {
    const { host: bare, owner } = splitHost(host);
    if (found.has(host)) continue;
    if (owner !== null) {
      // Another computer answers where this one did, the connection is gone that
      // alone knew it, or its words found others in their place.
      const computer = computers[owner];
      if (reachable.has(owner) || computer?.replaced !== true) continue;
      found.set(host, { host, name: computer.name || plainName(bare) });
      continue;
    }
    const those = known.filter(({ hosts }) => hosts.has(host));
    const isWaiting = those.length === 1 && ![...reachable].some((own) => those[0]?.names.has(own));
    // Nobody here has the name, and somebody signed out on this device since: the
    // words can be another person's. They stay unseen, as they were.
    const isForeign = those.length === 0 && accountMark() !== null;
    if (!isWaiting && !isForeign && !isListing) found.set(host, { host, name: plainName(bare) });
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

/** Moves old words as computers answer and list their threads, until none is left. */
export function start(): void {
  if (started) return;
  started = true;
  setOnlyOne((host) => {
    const those = named(host);
    return those === null ? null : those.length === 1;
  });
  let isDue = false;
  const look = () => {
    isDue = false;
    rereadOldEntries();
    if (oldEntries().length > 0) moveOld();
    for (const listener of [...listeners]) listener();
  };
  const soon = () => {
    if (isDue) return;
    isDue = true;
    setTimeout(look, 250);
  };
  onConnectionReady(soon);
  remoteStore.subscribe(soon);
  let { threads, elsewhere, loadingThreads } = store.getState();
  store.subscribe(() => {
    const now = store.getState();
    const isSame = now.threads === threads && now.elsewhere === elsewhere;
    if (isSame && now.loadingThreads === loadingThreads) return;
    ({ threads, elsewhere, loadingThreads } = now);
    if (oldEntries().length > 0) soon();
  });
  soon();
}
