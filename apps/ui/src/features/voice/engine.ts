import { useSyncExternalStore } from "react";

import { tauriInternals } from "@/lib/platform/tauri";

/**
 * Where dictation turns speech into text (ADR-111).
 *
 * - `browser`: the browser's own speech recognition (Chrome, Edge, Safari).
 *   Only offered in a real browser: the Tauri webviews expose the API without
 *   a working service behind it.
 * - `host`: the device records, and the host the composer belongs to sends
 *   the audio to the text generator picked in Settings → Voice. The key stays
 *   on the host.
 */
export type DictationEngine = "browser" | "host";

/** This device's choice in Settings → Voice. */
export type DictationPreference = "auto" | DictationEngine | "off";

/** What this device and host can do right now. */
export type DictationAbilities = {
  /** The page has speech recognition and runs in a browser, not a webview. */
  browserSpeech: boolean;
  /** The page can record audio (getUserMedia + MediaRecorder). */
  recorder: boolean;
  /** The host has a dictation generator and model set up. */
  hostReady: boolean;
};

/** Why no engine is available, for the Settings hint. */
export type DictationUnavailable =
  | "off"
  | "browserUnsupported"
  | "hostNotSetUp"
  | "recorderUnsupported"
  | "nothing";

export type DictationChoice =
  | { engine: DictationEngine; reason: null }
  | { engine: null; reason: DictationUnavailable };

function hostChoice(abilities: DictationAbilities): DictationChoice {
  if (!abilities.recorder) return { engine: null, reason: "recorderUnsupported" };
  if (!abilities.hostReady) return { engine: null, reason: "hostNotSetUp" };
  return { engine: "host", reason: null };
}

/**
 * Picks the engine for this device. Auto prefers the browser's own engine,
 * which needs no setup, then the host. A picked engine that cannot run here
 * is never swapped for the other one silently: the button hides and Settings
 * says why.
 */
export function chooseDictationEngine(
  preference: DictationPreference,
  abilities: DictationAbilities,
): DictationChoice {
  switch (preference) {
    case "off":
      return { engine: null, reason: "off" };
    case "browser":
      return abilities.browserSpeech
        ? { engine: "browser", reason: null }
        : { engine: null, reason: "browserUnsupported" };
    case "host":
      return hostChoice(abilities);
    case "auto": {
      if (abilities.browserSpeech) return { engine: "browser", reason: null };
      const host = hostChoice(abilities);
      if (host.engine) return host;
      return { engine: null, reason: abilities.recorder ? "hostNotSetUp" : "nothing" };
    }
  }
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

/** The part of the Web Speech API dictation uses. */
export type SpeechRecognitionLike = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onaudiostart?: (() => void) | null;
  onresult: ((event: SpeechResultEvent) => void) | null;
  onerror: ((event: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
};

export type SpeechResultEvent = {
  resultIndex: number;
  results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }>;
};

/** The speech recognition constructor, when this page may use it. */
export function speechRecognitionCtor(
  scope: typeof globalThis = globalThis,
): SpeechRecognitionCtor | null {
  // A Tauri webview (WebView2, WKWebView, Android WebView) either lacks the
  // API or exposes one that fails with a network error, so it never counts.
  if (tauriInternals()) return null;
  const candidate =
    (scope as unknown as { SpeechRecognition?: SpeechRecognitionCtor }).SpeechRecognition ??
    (scope as unknown as { webkitSpeechRecognition?: SpeechRecognitionCtor })
      .webkitSpeechRecognition;
  return typeof candidate === "function" ? candidate : null;
}

/** Whether this page can record audio for the host. */
export function canRecord(scope: typeof globalThis = globalThis): boolean {
  const media = (scope as { navigator?: Navigator }).navigator?.mediaDevices;
  return (
    typeof (scope as { MediaRecorder?: unknown }).MediaRecorder === "function" &&
    typeof media?.getUserMedia === "function"
  );
}

const PREFERENCE_KEY = "rein.voice.engine";
const PREFERENCES: readonly DictationPreference[] = ["auto", "browser", "host", "off"];

function readPreference(): DictationPreference {
  try {
    const stored = window.localStorage.getItem(PREFERENCE_KEY);
    return PREFERENCES.find((value) => value === stored) ?? "auto";
  } catch {
    return "auto";
  }
}

let preference: DictationPreference = typeof window === "undefined" ? "auto" : readPreference();
/** Set once the browser engine failed in a way that will not recover this session. */
let browserBroken = false;
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function dictationPreference(): DictationPreference {
  return preference;
}

export function setDictationPreference(next: DictationPreference): void {
  preference = next;
  try {
    window.localStorage.setItem(PREFERENCE_KEY, next);
  } catch {
    // Non-fatal: the choice applies for this session.
  }
  notify();
}

export function useDictationPreference(): DictationPreference {
  return useSyncExternalStore(subscribe, dictationPreference, dictationPreference);
}

/**
 * Marks the browser engine unusable for this session: the page has the API
 * but no service answers (Brave, a Chromium build without Google's keys).
 */
export function markBrowserSpeechBroken(): void {
  if (browserBroken) return;
  browserBroken = true;
  notify();
}

export function browserSpeechBroken(): boolean {
  return browserBroken;
}

export function useBrowserSpeechBroken(): boolean {
  return useSyncExternalStore(subscribe, browserSpeechBroken, browserSpeechBroken);
}

/** Exposed for tests. */
export function resetDictationPreferenceForTests(): void {
  preference = "auto";
  browserBroken = false;
  notify();
}
