/**
 * Prompt links waiting for the person, and the one they accepted.
 *
 * A link arrives from the system (a `rein://` link the desktop or phone app
 * was opened with) or from this page's own address. Each becomes an offer in
 * a short queue, shown one at a time: a second link never takes the place of
 * the one being read, under the person's click.
 *
 * Accepting hands the link to the new-thread draft (`useAcceptedPromptLink`),
 * which fills in its box and pickers. Nothing here, or there, starts a
 * thread. Offers live in memory only: words from a link are not saved before
 * the person takes them.
 */
import { useSyncExternalStore } from "react";

import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";
import type { NewThreadTarget } from "@/lib/store/appStore";
import { type PromptLink, type PromptLinkReading, readPromptLink } from "./promptLink";

/**
 * One link as read, usable or not. A new object for every link, with an `id`
 * of its own: two links with the same words are still two offers.
 */
export type PromptLinkOffer = { id: number; reading: PromptLinkReading };

/** An accepted link, for the one draft that was opened for it. */
export type AcceptedPromptLink = { target: NewThreadTarget; link: PromptLink };

/** Most links kept waiting; more than this is not a person clicking. */
const MAX_OFFERS = 5;

let offers: readonly PromptLinkOffer[] = [];
let lastOfferId = 0;
let accepted: AcceptedPromptLink | null = null;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * Offers `raw` when it is a prompt link; false when it is some other link,
 * for the caller to handle.
 */
export function offerPromptLink(raw: string): boolean {
  const reading = readPromptLink(raw);
  if (reading === null) return false;
  if (offers.length < MAX_OFFERS) {
    lastOfferId += 1;
    offers = [...offers, { id: lastOfferId, reading }];
    emit();
  }
  return true;
}

/** The offer on screen, or null. */
export function currentPromptLink(): PromptLinkOffer | null {
  return offers[0] ?? null;
}

export function usePromptLinkOffer(): PromptLinkOffer | null {
  return useSyncExternalStore(subscribe, currentPromptLink, currentPromptLink);
}

/** Forgets `offer` (answered, or the one on screen); the next one shows. */
export function closePromptLink(offer: PromptLinkOffer | null = currentPromptLink()): void {
  if (offer === null || !offers.includes(offer)) return;
  offers = offers.filter((other) => other !== offer);
  emit();
}

/** Hands an accepted link to the draft opened for it, replacing an older one. */
export function handToDraft(next: AcceptedPromptLink | null): void {
  if (accepted === next) return;
  accepted = next;
  emit();
}

export function acceptedPromptLink(): AcceptedPromptLink | null {
  return accepted;
}

export function useAcceptedLink(): AcceptedPromptLink | null {
  return useSyncExternalStore(subscribe, acceptedPromptLink, acceptedPromptLink);
}

/** Test hook. */
export function resetPromptLinksForTests(): void {
  offers = [];
  accepted = null;
  emit();
}

/** Takes a prompt link out of this page's address and offers it. */
function readAddress(): void {
  const { hash, pathname, search } = window.location;
  if (!offerPromptLink(hash)) return;
  // Off the address bar and out of history: a reload must not offer it
  // again, and the words are not left in a link the person may copy.
  window.history.replaceState(window.history.state, "", `${pathname}${search}`);
}

/** Takes the links the desktop shell kept. */
async function takeFromShell(): Promise<void> {
  try {
    const links = await tauriInternals()?.invoke<unknown>("prompt_links_take");
    if (!Array.isArray(links)) return;
    for (const link of links) if (typeof link === "string") offerPromptLink(link);
  } catch {
    // An older shell keeps none.
  }
}

/**
 * Watches for prompt links while the app runs; returns the stop. The phone's
 * arrive through `lib/platform/mobile.ts` with its other links. A window that
 * shows one conversation leaves them to the main window.
 */
export function watchPromptLinks(): () => void {
  const shell = secretShell();
  if (shell === "mobile" || isConversationWindow()) return () => undefined;
  if (shell === "web") {
    readAddress();
    window.addEventListener("hashchange", readAddress);
    return () => window.removeEventListener("hashchange", readAddress);
  }
  let stopped = false;
  let unlisten: (() => void) | null = null;
  // Listening first, so a link that lands between the two is not missed.
  void listenOnShell("rein://prompt-link", () => void takeFromShell())
    .then((stop) => {
      if (stopped) stop();
      else unlisten = stop;
    })
    .catch(() => undefined)
    .finally(() => {
      if (!stopped) void takeFromShell();
    });
  return () => {
    stopped = true;
    unlisten?.();
  };
}
