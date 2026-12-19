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
 * dropped by a restart is simply opened again: the phone records a launch
 * link as handled only once the person answers its offer (yes or no), so an
 * app killed before the answer offers the same link again on its next cold
 * start (`deliveredLinks.ts`). A browser page opened with `?pair=` offers it
 * the same way; boot took the link off the address bar, so a reload before
 * the answer drops it, and the person opens the link again.
 */

import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import type { DaemonLinkOffer } from "./daemonLink";
import { markDelivered } from "./deliveredLinks";

/** The directly paired computer a direct offer would take the place of. */
export type ReplacedComputer = { endpoint: string; label: string | null };

export type DirectLinkOffer = {
  kind: "direct";
  raw: string;
  /** The endpoint as the link names it (`host:port` or a `ws(s)://` URL). */
  address: string;
  /** The name the link gives itself. Written by whoever made the link. */
  label: string | null;
  /** The daemon key the link names. */
  daemonPublic: string;
  /** The key of the direct computer in use when this was offered, or null. */
  inUse: string | null;
  /** Whether this device already uses the daemon key the link names. */
  known: boolean;
  /** The direct computer it would replace, or null when there is none. */
  replaces: ReplacedComputer | null;
  /** The computer in use changed after the person first saw this offer. */
  changed: boolean;
};

export type LinkOffer =
  | DirectLinkOffer
  /** A browser tab's `?daemon=` / `?token=` link (ADR-232). */
  | DaemonLinkOffer
  | {
      kind: "connect";
      raw: string;
      /** The rein-connect server the link names. */
      relay: string;
      machineId: string;
    };

/**
 * The offer for a decoded direct link, measured against the direct computer
 * in use now. `changed` says it replaces an offer measured against another.
 */
export function directLinkOffer(
  link: { raw: string; endpoint: string; label: string | null; daemonPublic: string },
  inUse: { endpoint: string; daemonPublic: string; label: string | null } | null,
  changed = false,
): DirectLinkOffer {
  const known = inUse !== null && inUse.daemonPublic === link.daemonPublic;
  return {
    kind: "direct",
    raw: link.raw,
    address: link.endpoint,
    label: link.label,
    daemonPublic: link.daemonPublic,
    inUse: inUse?.daemonPublic ?? null,
    known,
    replaces: inUse !== null && !known ? { endpoint: inUse.endpoint, label: inUse.label } : null,
    changed,
  };
}

let shown: LinkOffer | null = null;
let waiting: LinkOffer | null = null;
let watching = false;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

/** Whether answers are recorded in the launch-link ledger: the phone shell only. */
let recordingAnswers = false;

/**
 * The phone shell reads its launch links through the delivered ledger
 * (`deliveredLinks.ts`), so it asks for answers to be recorded there. A
 * browser page never reads that ledger: a `?pair=` it opens is a fresh choice
 * every time, so it writes nothing.
 */
export function recordAnsweredLaunchLinks(): void {
  recordingAnswers = true;
}

/**
 * The person answered the offer for `raw` (or another pairing took its
 * place): the launch link that made it is handled, so no later start offers
 * it again. Only a fingerprint is kept, never the link.
 */
function answered(raw: string): void {
  if (recordingAnswers) markDelivered([raw], () => true);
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
  answered(expected.raw);
  emit();
  return expected;
}

/**
 * Puts `next` on screen in place of `expected`, when the facts the person
 * read changed under it: a fresh look before any yes. False when `expected`
 * is no longer the offer on screen.
 */
export function replaceLinkOffer(expected: LinkOffer, next: LinkOffer): boolean {
  if (shown !== expected) return false;
  shown = next;
  emit();
  return true;
}

/** The person said no: the link is forgotten and nothing changed. */
export function dismissLinkOffer(): void {
  if (shown === null && waiting === null) return;
  for (const offer of [shown, waiting]) if (offer !== null) answered(offer.raw);
  shown = null;
  waiting = null;
  emit();
}
