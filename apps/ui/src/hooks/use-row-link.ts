import { useSyncExternalStore } from "react";
import type { ConnectionSnapshot } from "@/lib/client/types";
import { type AppState, getState, store } from "@/lib/store/appStore";
import { type MachineKey, machineOfRow } from "@/lib/store/machines";
import type { RowLink } from "@/lib/threadStatus";

/** A link that heals within this never shows, as for the shell's own notices. */
const GRACE_MS = 3_000;

type Link = { status: ConnectionSnapshot["status"]; word: RowLink; timer: number | null };

/** Each connected computer's link, while a row asks; the one in front may have no key yet. */
const links = new Map<MachineKey | null, Link>();
const readers = new Set<() => void>();
let unwatch: (() => void) | null = null;

function connections(state: AppState): Array<[MachineKey | null, ConnectionSnapshot]> {
  return [
    [state.focus, state.connection],
    ...Object.entries(state.elsewhere).map(([key, slice]): [MachineKey, ConnectionSnapshot] => [
      key,
      slice.connection,
    ]),
  ];
}

function drop(key: MachineKey | null): void {
  const timer = links.get(key)?.timer;
  if (timer != null) window.clearTimeout(timer);
  links.delete(key);
}

/** Follows every computer's link; the rows hear only when a word changed. */
function follow(): void {
  let changed = false;
  const seen = new Set<MachineKey | null>();
  for (const [key, connection] of connections(getState())) {
    seen.add(key);
    const { status } = connection;
    const known = links.get(key);
    if (known?.status === status) continue;
    const before = known?.word ?? "up";
    // The same drop still: it keeps its word and its grace, so a computer that
    // is dialed again and again does not make its rows blink.
    if (known && status !== "online" && status !== "offline" && known.status !== "online") {
      known.status = status;
      continue;
    }
    drop(key);
    const link: Link = { status, word: status === "offline" ? "offline" : "up", timer: null };
    if (status !== "online" && status !== "offline") {
      const down = Date.now() - (connection.downSince ?? Date.now());
      link.timer = window.setTimeout(
        () => {
          link.timer = null;
          link.word = "reconnecting";
          for (const reader of [...readers]) reader();
        },
        Math.max(0, GRACE_MS - down),
      );
    }
    links.set(key, link);
    if (link.word !== before) changed = true;
  }
  for (const key of [...links.keys()]) if (!seen.has(key)) drop(key);
  if (changed) for (const reader of [...readers]) reader();
}

function subscribe(reader: () => void): () => void {
  readers.add(reader);
  if (unwatch === null) {
    unwatch = store.subscribe(follow);
    follow();
  }
  return () => {
    readers.delete(reader);
    if (readers.size > 0) return;
    unwatch?.();
    unwatch = null;
    for (const key of [...links.keys()]) drop(key);
  };
}

/**
 * This device's link to the computer of a row that says its agent runs, else
 * `up`. A row draws again only when its own answer changes, so a computer that
 * goes away redraws just the rows whose word it takes back.
 */
export function useRowLink(threadId: string, asks: boolean): RowLink {
  return useSyncExternalStore(subscribe, () => {
    if (!asks) return "up";
    const { focus } = getState();
    return links.get(machineOfRow(threadId, focus))?.word ?? "up";
  });
}
