/**
 * A pairing link waiting for the person's answer (ADR-230).
 *
 * A `rein://pair` link can come from anywhere: a web page, a chat, an email,
 * another app. So a link never pairs, claims or switches anything by itself.
 * The platform adapter checks it and offers it here; Add a computer shows the
 * offer, naming the computer and its address, and only an explicit tap there
 * acts on it. Until then the computer in use, any stored pairing and the
 * rein-connect session stay exactly as they were.
 *
 * A link that arrives while the app is hidden (the phone locked, the app in
 * the background) waits until the person is looking, so nothing appears or
 * moves on a screen nobody sees. Only one offer is kept: the newest link is
 * the one the person just opened.
 *
 * Nothing here is stored. An offer lives in memory for this page, so a link
 * dropped by a restart is simply opened again.
 */

import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";

/** The directly paired computer a direct offer would take the place of. */
export type ReplacedComputer = { endpoint: string; label: string | null };

export type LinkOffer =
  | {
      kind: "direct";
      raw: string;
      /** The endpoint as the link names it (`host:port` or a `ws(s)://` URL). */
      address: string;
      /** The name the link gives itself. Written by whoever made the link. */
      label: string | null;
      /** Whether this device already pinned the daemon key the link names. */
      known: boolean;
      /** The direct computer it would replace, or null when there is none. */
      replaces: ReplacedComputer | null;
    }
  | {
      kind: "connect";
      raw: string;
      /** The rein-connect server the link names. */
      relay: string;
      machineId: string;
    };

let shown: LinkOffer | null = null;
let waiting: LinkOffer | null = null;
let watching = false;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

function looking(): boolean {
  return typeof document === "undefined" || document.visibilityState !== "hidden";
}

function show(offer: LinkOffer): void {
  shown = offer;
  navigate(ADD_COMPUTER_ROUTE);
  emit();
}

function onVisibility(): void {
  if (!looking() || waiting === null) return;
  const offer = waiting;
  waiting = null;
  show(offer);
}

/**
 * Puts a checked link in front of the person on Add a computer, now if the
 * app is on screen, else as soon as it is.
 */
export function offerPairingLink(offer: LinkOffer): void {
  if (looking()) {
    waiting = null;
    show(offer);
    return;
  }
  waiting = offer;
  if (!watching && typeof document !== "undefined") {
    watching = true;
    document.addEventListener("visibilitychange", onVisibility);
  }
}

/** The offer on screen, or null. */
export function currentLinkOffer(): LinkOffer | null {
  return shown;
}

/** Calls `listener` whenever the offer changes. Returns the unsubscribe. */
export function subscribeLinkOffer(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * The person said yes: returns the offer they answered and clears it, so a
 * second tap cannot act on it twice. Null when it was already answered.
 */
export function takeLinkOffer(expected: LinkOffer): LinkOffer | null {
  if (shown !== expected) return null;
  shown = null;
  emit();
  return expected;
}

/** The person said no: the link is forgotten and nothing changed. */
export function dismissLinkOffer(): void {
  if (shown === null && waiting === null) return;
  shown = null;
  waiting = null;
  emit();
}
