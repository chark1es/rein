import type { VoiceWordsView } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";

import { fillersRemoved, removeFillers } from "./fillerWords";
import type { DictationCallbacks, DictationSession } from "./session";
import { applySpellings } from "./spellings";
import {
  cleanTranscript,
  type DictationProject,
  MAX_CLEANUP_CHARS,
  readVoiceWords,
  voiceWordsSupported,
} from "./voiceWords";

export type PolishOptions = {
  /** The spoken language's tag, or `null` when the engine works it out. */
  language: string | null;
  /** Whose spellings apply; `null` when the host is not known. */
  project: DictationProject | null;
};

export type PolishCallbacks = DictationCallbacks & {
  /** The model did not clean the transcript up; `onText` still follows with it. */
  onCleanupFailed: (message: string | null) => void;
};

/** What this device and the project's spellings do to a transcript, without a model. */
export function tidyTranscript(
  heard: string,
  language: string | null,
  words: VoiceWordsView | null,
): string {
  const text = fillersRemoved() ? removeFillers(heard, language) : heard.trim();
  return applySpellings(text, words?.spellings ?? []);
}

/**
 * Runs a dictation session and finishes its transcript before handing it on
 * (ADR-282), the same way for either engine: filler sounds go, the project's
 * spellings apply, and then, only when the person picked a cleanup model on
 * the host, that model gets the text.
 *
 * A step that fails never loses what was said: the text goes on without it.
 * The session's own discard and suspend cover this step too.
 */
export function polishDictation(
  start: (callbacks: DictationCallbacks) => DictationSession,
  { language, project }: PolishOptions,
  callbacks: PolishCallbacks,
): DictationSession {
  let over = false;
  let words: VoiceWordsView | null = null;
  /** The tidied transcript, once the engine has answered. */
  let heard: string | null = null;

  const deliver = (text: string) => {
    if (over) return;
    over = true;
    callbacks.onText(text);
  };

  const finish = async (raw: string) => {
    const text = tidyTranscript(raw, language, words);
    heard = text;
    if (!text || !words?.cleanup.generator_id || text.length > MAX_CLEANUP_CHARS) {
      deliver(text);
      return;
    }
    callbacks.onPhase("transcribing");
    try {
      const cleaned = await cleanTranscript(text, project?.path ?? null);
      deliver(applySpellings(cleaned, words.spellings));
    } catch (error) {
      if (over) return;
      callbacks.onCleanupFailed(errorWords(toProtoError(error)).message);
      deliver(text);
    }
  };

  // Read while the person speaks, so stopping rarely waits for it.
  let reading: Promise<void> | null = null;
  if (project && voiceWordsSupported()) {
    reading = readVoiceWords(project)
      // A folder the host does not serve still has the host's cleanup model.
      .catch(() => readVoiceWords({ ...project, path: null }))
      .then((view) => {
        words = view;
      })
      .catch(() => undefined)
      .finally(() => {
        reading = null;
      });
  }

  const session = start({
    onPhase: (phase) => {
      if (!over) callbacks.onPhase(phase);
    },
    onCut: (reason) => {
      if (!over) callbacks.onCut?.(reason);
    },
    onFailure: (failure) => {
      if (over) return;
      over = true;
      callbacks.onFailure(failure);
    },
    onText: (raw) => {
      if (over) return;
      if (!reading) {
        void finish(raw);
        return;
      }
      heard = tidyTranscript(raw, language, null);
      callbacks.onPhase("transcribing");
      void reading.then(() => {
        if (!over) void finish(raw);
      });
    },
  });

  return {
    finish: session.finish,
    discard() {
      over = true;
      session.discard();
    },
    suspend() {
      if (over) return;
      if (heard === null) {
        session.suspend();
        return;
      }
      // The words are here already; only their polish went with the host.
      if (words?.cleanup.generator_id) callbacks.onCleanupFailed(null);
      deliver(heard);
    },
  };
}
