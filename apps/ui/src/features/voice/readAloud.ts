import { useSyncExternalStore } from "react";

import { activeLocale, i18n } from "@/lib/i18n";
import { store as appStore, getState } from "@/lib/store/appStore";
import { storedSetting } from "@/lib/storedSetting";
import { pushToast } from "@/lib/toast";

import { speakableText, spokenLanguage, spokenPieces } from "./speakable";

/**
 * Reads a reply aloud with the device's own speech synthesis (ADR-282).
 *
 * One reply is read at a time. It stops when the person presses the button
 * again, opens another thread, starts dictating or closes the page. The
 * voice and speed are this device's: voices differ on every one.
 */

/** Speeds offered in Settings → Voice; 1 is the voice's own. */
export const READ_ALOUD_RATES = [0.75, 1, 1.25, 1.5, 1.75, 2] as const;

export type ReadAloudPrefs = {
  /** The voice's `voiceURI`, or `null` to pick one for the text's language. */
  voice: string | null;
  rate: number;
};

/** A voice that never starts within this is reported instead of waited for. */
export const START_TIMEOUT_MS = 8_000;

const KEY = "rein.voice.readAloud";
const DEFAULTS: ReadAloudPrefs = { voice: null, rate: 1 };
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

const prefs = storedSetting<ReadAloudPrefs>({
  key: KEY,
  read: () => {
    try {
      const stored = JSON.parse(window.localStorage.getItem(KEY) ?? "null") as Partial<
        Record<keyof ReadAloudPrefs, unknown>
      > | null;
      return {
        voice: typeof stored?.voice === "string" ? stored.voice : null,
        rate: READ_ALOUD_RATES.find((rate) => rate === stored?.rate) ?? DEFAULTS.rate,
      };
    } catch {
      return DEFAULTS;
    }
  },
  write: (value) => window.localStorage.setItem(KEY, JSON.stringify(value)),
  onChange: changed,
});

export function setReadAloudPrefs(patch: Partial<ReadAloudPrefs>): void {
  prefs.update((latest) => ({ ...latest, ...patch }));
}

export function useReadAloudPrefs(): ReadAloudPrefs {
  return useSyncExternalStore(subscribe, prefs.get, prefs.get);
}

/** The device's speech synthesis; some webviews (Android's) have none. */
function synthesis(): SpeechSynthesis | null {
  if (typeof window === "undefined" || typeof SpeechSynthesisUtterance !== "function") return null;
  return window.speechSynthesis ?? null;
}

export function readAloudSupported(): boolean {
  return synthesis() !== null;
}

let voiceList: SpeechSynthesisVoice[] = [];

/** The device's voices, one entry each; browsers fill the list a moment after load. */
export function readAloudVoices(): SpeechSynthesisVoice[] {
  const seen = new Set<string>();
  const next = (synthesis()?.getVoices() ?? []).filter(
    ({ voiceURI }) => !seen.has(voiceURI) && seen.add(voiceURI),
  );
  // The same list keeps its identity, so a component reading it settles.
  const same =
    next.length === voiceList.length &&
    next.every((voice, index) => voice.voiceURI === voiceList[index]?.voiceURI);
  if (!same) voiceList = next;
  return voiceList;
}

export function useReadAloudVoices(): SpeechSynthesisVoice[] {
  return useSyncExternalStore(
    (listener) => {
      const speech = synthesis();
      speech?.addEventListener?.("voiceschanged", listener);
      return () => speech?.removeEventListener?.("voiceschanged", listener);
    },
    readAloudVoices,
    readAloudVoices,
  );
}

/**
 * The picked voice, or one on this device for `language`. `null` leaves it to
 * the browser, whose own choice may be an online voice.
 */
export function chooseVoice(
  voices: readonly SpeechSynthesisVoice[],
  picked: string | null,
  language: string,
): SpeechSynthesisVoice | null {
  const chosen = picked ? voices.find((voice) => voice.voiceURI === picked) : undefined;
  if (chosen) return chosen;
  // Android writes `en_US`.
  const tag = (value: string) => value.toLowerCase().replaceAll("_", "-");
  const wanted = tag(language);
  const primary = wanted.split("-")[0];
  const local = voices.filter(
    (voice) => voice.localService && tag(voice.lang).split("-")[0] === primary,
  );
  return (
    local.find((voice) => voice.default) ??
    local.find((voice) => tag(voice.lang) === wanted) ??
    local[0] ??
    null
  );
}

type Reading = {
  id: string;
  /** Ends the reading's own listeners and timer. */
  release: () => void;
  /** Held here: some browsers drop an utterance nothing refers to, and its events. */
  utterance: SpeechSynthesisUtterance | null;
};

let reading: Reading | null = null;

/** Whether `id` is being read aloud now. */
export function useReadingAloud(id: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => reading?.id === id,
    () => false,
  );
}

/** Stops reading; with `id`, only that one. */
export function stopReadAloud(id?: string): void {
  const current = reading;
  if (!current || (id !== undefined && current.id !== id)) return;
  reading = null;
  current.release();
  synthesis()?.cancel();
  changed();
}

/** Calls `leave` once the thread is no longer the one on screen. */
function whenThreadLeft(threadId: string, leave: () => void): () => void {
  return appStore.subscribe(() => {
    const { route, selectedThreadId } = getState().ui;
    const shown =
      route.kind === "thread"
        ? route.threadId === threadId
        : route.kind === "ide" && selectedThreadId === threadId;
    if (!shown) leave();
  });
}

function reportFailure(): void {
  const t = i18n.getFixedT(null, "thread", "message");
  pushToast({ variant: "error", title: t("readAloudFailed"), description: t("readAloudVoice") });
}

/**
 * Reads `markdown` aloud as `id`, replacing whatever was being read. With
 * `threadId`, leaving that thread stops it.
 */
export function startReadAloud(id: string, markdown: string, threadId: string | null = null): void {
  const speech = synthesis();
  if (!speech) return;
  stopReadAloud();
  const text = speakableText(markdown);
  const pieces = spokenPieces(text);
  if (pieces.length === 0) {
    pushToast({
      variant: "info",
      title: i18n.getFixedT(null, "thread", "message")("readAloudNothing"),
    });
    return;
  }
  const { voice: picked, rate } = prefs.get();
  const language = spokenLanguage(text, activeLocale());
  const voice = chooseVoice(readAloudVoices(), picked, language);

  let timer: ReturnType<typeof setTimeout> | null = null;
  const settle = () => {
    if (timer) clearTimeout(timer);
    timer = null;
  };
  const stop = () => stopReadAloud(id);
  const unwatch = threadId ? whenThreadLeft(threadId, stop) : () => undefined;
  // The browser would go on speaking after the page is gone.
  window.addEventListener("pagehide", stop);
  const current: Reading = {
    id,
    utterance: null,
    release: () => {
      settle();
      unwatch();
      window.removeEventListener("pagehide", stop);
    },
  };
  reading = current;

  const fail = () => {
    if (reading !== current) return;
    stop();
    reportFailure();
  };
  const speak = (index: number) => {
    if (reading !== current) return;
    const piece = pieces[index];
    if (piece === undefined) {
      stop();
      return;
    }
    const utterance = new SpeechSynthesisUtterance(piece);
    utterance.lang = voice?.lang ?? language;
    if (voice) utterance.voice = voice;
    utterance.rate = rate;
    utterance.onstart = settle;
    utterance.onend = () => {
      settle();
      speak(index + 1);
    };
    // `stop` ended this reading first when it was the one that interrupted.
    utterance.onerror = fail;
    current.utterance = utterance;
    timer = setTimeout(fail, START_TIMEOUT_MS);
    speech.speak(utterance);
  };
  speak(0);
  changed();
}

/** Exposed for tests. */
export function resetReadAloudForTests(): void {
  reading?.release();
  reading = null;
  voiceList = [];
  prefs.update(() => DEFAULTS);
}
