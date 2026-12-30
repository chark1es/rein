/**
 * Suggested next prompt (ADR-143).
 *
 * After a Claude Code or Codex turn completes, the daemon puts the harness's
 * prediction of the person's next message on the thread summary
 * (`suggested_prompt`). The empty composer offers it as its placeholder: Tab
 * or Right Arrow takes it, Escape dismisses it, and on a phone a tap target
 * does what Tab does.
 *
 * A dismissal is this device's own and lives in memory, like T3 Code's: it is
 * shared by every composer showing the thread and survives a remount, and is
 * keyed by the turn the suggestion was predicted after, so dismissing one never
 * hides the next.
 */

import { useCallback, useEffect, useState, useSyncExternalStore } from "react";

import type { ThreadSummary } from "@/gen";
import { threadKey } from "@/lib/store/pageOwner";

type Listener = () => void;

let dismissed: ReadonlySet<string> = new Set();
const listeners = new Set<Listener>();

function subscribe(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function readDismissed(): ReadonlySet<string> {
  return dismissed;
}

/** The key a dismissal is kept under: the thread on its computer, and the turn it followed. */
export function suggestionKey(host: string, threadId: string, turnId: string): string {
  return threadKey(threadId, host, turnId);
}

/** Hides the suggestion predicted after `turnId` on this device. */
export function dismissSuggestion(host: string, threadId: string, turnId: string): void {
  const key = suggestionKey(host, threadId, turnId);
  if (dismissed.has(key)) return;
  dismissed = new Set(dismissed).add(key);
  for (const listener of listeners) listener();
}

/** Suggestions a screen reader was already told about on this device. */
const announced = new Set<string>();

/** Forgets every dismissal and announcement (tests). */
export function resetDismissedSuggestions(): void {
  dismissed = new Set();
  announced.clear();
  for (const listener of listeners) listener();
}

/**
 * The words a polite live region speaks for the offered suggestion: each
 * suggestion once per device, so going back to a thread, or a composer that
 * remounts, does not read it again. Empty otherwise.
 */
export function useSuggestionAnnouncement(
  offered: OfferedSuggestion,
  words: (text: string) => string,
): string {
  const [announcement, setAnnouncement] = useState("");
  const { key, text } = offered;
  useEffect(() => {
    if (key === null || text === null) {
      setAnnouncement("");
      return;
    }
    if (announced.has(key)) return;
    announced.add(key);
    setAnnouncement(words(text));
  }, [key, text, words]);
  return announcement;
}

/**
 * The text accepting a suggestion puts in the box, or `null` when the box is
 * no longer empty: an accept that lands after the person started typing must
 * never prepend the suggestion to their words.
 */
export function suggestionToAccept(suggestion: string | null, draft: string): string | null {
  return suggestion !== null && draft.length === 0 ? suggestion : null;
}

/** What a composer knows about whether it could offer a suggestion now. */
export type SuggestionContext = {
  /** The box holds no text, files or chips. */
  empty: boolean;
  /** The composer can't take a suggestion now: a turn runs, a queued message is open, the daemon is out of reach. */
  blocked: boolean;
};

/** The suggestion a composer offers now, and how to dismiss it. */
export type OfferedSuggestion = {
  text: string | null;
  /** The key the offered suggestion is kept under, for announcing it once. */
  key: string | null;
  dismiss: () => void;
};

/**
 * The suggestion `summary` carries, while the composer is empty, nothing
 * blocks it and this device has not dismissed it.
 */
export function useOfferedSuggestion(
  summary: ThreadSummary,
  context: SuggestionContext,
): OfferedSuggestion {
  const dismissedKeys = useSyncExternalStore(subscribe, readDismissed, readDismissed);
  const suggestion = summary.suggested_prompt;
  const key = suggestion
    ? suggestionKey(summary.host, summary.thread_id, suggestion.turn_id)
    : null;
  const offered =
    suggestion &&
    key !== null &&
    context.empty &&
    !context.blocked &&
    suggestion.text.trim().length > 0 &&
    !dismissedKeys.has(key);
  const host = summary.host;
  const threadId = summary.thread_id;
  const turnId = suggestion?.turn_id ?? null;
  const dismiss = useCallback(() => {
    if (turnId !== null) dismissSuggestion(host, threadId, turnId);
  }, [host, threadId, turnId]);
  return offered ? { text: suggestion.text, key, dismiss } : { text: null, key: null, dismiss };
}

/**
 * Whether a key press accepts or dismisses the offered suggestion: plain Tab
 * or Right Arrow accepts, plain Escape dismisses. Any modifier leaves the key
 * to whatever else uses it (Shift+Tab still moves focus back).
 */
export function suggestionKeyAction(event: {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}): "accept" | "dismiss" | null {
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return null;
  if (event.key === "Tab" || event.key === "ArrowRight") return "accept";
  if (event.key === "Escape") return "dismiss";
  return null;
}

/**
 * How tall a textarea must be to show its whole placeholder, in pixels.
 *
 * The browser sizes a textarea by its value, so an empty box is one line high
 * however long its placeholder. The phone's box grows to show all of why it
 * can't send now, as it would for the same words typed. Measured on an
 * off-screen copy with the same width and text styles.
 */
export function placeholderHeight(element: HTMLTextAreaElement): number {
  if (!element.placeholder || typeof document === "undefined") return 0;
  const probe = measuringCopy(element);
  probe.value = element.placeholder;
  const height = probe.scrollHeight;
  probe.remove();
  return height;
}

/**
 * How wide the textarea's placeholder is on one line, without padding, in
 * pixels: what the phone composer's layout rule (ADR-165) compares with its
 * one-row slot while an empty box says why it can't send.
 */
export function placeholderWidth(element: HTMLTextAreaElement): number {
  if (!element.placeholder || typeof document === "undefined") return 0;
  const probe = measuringCopy(element);
  probe.style.whiteSpace = "pre";
  probe.style.width = "0px";
  probe.style.paddingLeft = "0px";
  probe.style.paddingRight = "0px";
  probe.value = element.placeholder;
  const width = probe.scrollWidth;
  probe.remove();
  return width;
}

/** An off-screen textarea with `element`'s width and text styles. */
function measuringCopy(element: HTMLTextAreaElement): HTMLTextAreaElement {
  const probe = document.createElement("textarea");
  const style = window.getComputedStyle(element);
  for (const property of [
    "box-sizing",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "letter-spacing",
    "line-height",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "white-space",
    "word-break",
    "overflow-wrap",
  ]) {
    probe.style.setProperty(property, style.getPropertyValue(property));
  }
  probe.setAttribute("aria-hidden", "true");
  probe.tabIndex = -1;
  probe.rows = 1;
  probe.style.position = "absolute";
  probe.style.visibility = "hidden";
  probe.style.pointerEvents = "none";
  probe.style.top = "-9999px";
  probe.style.left = "-9999px";
  probe.style.height = "auto";
  probe.style.overflow = "hidden";
  probe.style.width = `${element.getBoundingClientRect().width}px`;
  document.body.appendChild(probe);
  return probe;
}
