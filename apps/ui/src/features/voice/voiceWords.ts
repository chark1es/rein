import type { HostId, PreferredSpelling, TranscriptCleanup, VoiceWordsView } from "@/gen";
import { getClient } from "@/lib/store/appStore";

/**
 * The words the host keeps for dictation (ADR-276): a project's preferred
 * spellings and the model that cleans up a transcript. An older daemon keeps
 * neither, so nothing is asked of it.
 */

/** Where the words are dictated for; `path` is `null` for a chat. */
export type DictationProject = { host: string; path: string | null };

/** The longest transcript the host's cleanup model is sent (`MAX_CLEANUP_CHARS`). */
export const MAX_CLEANUP_CHARS = 16_000;
/** A little longer than the host gives the cleanup model (45 s). */
export const CLEANUP_TIMEOUT_MS = 50_000;
/** Words that have not come back by then are done without. */
const READ_TIMEOUT_MS = 8_000;

export function voiceWordsSupported(): boolean {
  return getClient().voiceWords === true;
}

type ViewRequest =
  | { type: "get"; host: HostId; path?: string }
  | { type: "set_spellings"; host: HostId; path: string; spellings: PreferredSpelling[] }
  | { type: "set_cleanup"; host: HostId; cleanup: TranscriptCleanup };

async function ask(request: ViewRequest): Promise<VoiceWordsView> {
  const response = await getClient().request(
    { type: "voice_words", request },
    { timeoutMs: READ_TIMEOUT_MS },
  );
  return response.type === "voice_words"
    ? response.view
    : { spellings: [], cleanup: { generator_id: null, model: null } };
}

export function readVoiceWords({ host, path }: DictationProject): Promise<VoiceWordsView> {
  return ask({ type: "get", host: host as HostId, ...(path ? { path } : {}) });
}

export function saveSpellings(
  host: string,
  path: string,
  spellings: PreferredSpelling[],
): Promise<VoiceWordsView> {
  return ask({ type: "set_spellings", host: host as HostId, path, spellings });
}

export function saveCleanup(host: string, cleanup: TranscriptCleanup): Promise<VoiceWordsView> {
  return ask({ type: "set_cleanup", host: host as HostId, cleanup });
}

/** `text` cleaned up by the host's cleanup model. */
export async function cleanTranscript(text: string, path: string | null): Promise<string> {
  const response = await getClient().request(
    { type: "voice_words", request: { type: "clean", text, ...(path ? { path } : {}) } },
    { timeoutMs: CLEANUP_TIMEOUT_MS },
  );
  return response.type === "transcription" ? response.text : text;
}
