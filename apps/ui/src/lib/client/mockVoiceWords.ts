/**
 * The mock daemon's words for dictation (ADR-282). It keeps spellings by
 * folder; the demo has no text generator, so cleanup starts and stays off.
 */
import type { PreferredSpelling, ResponseBody, VoiceWordsRequest } from "@/gen";

type VoiceWordsReply = Extract<ResponseBody, { type: "voice_words" | "transcription" }>;

export class MockVoiceWords {
  private readonly spellings = new Map<string, PreferredSpelling[]>();

  /** The answer, or `null` when the request needs a generator the demo lacks. */
  answer(request: VoiceWordsRequest): VoiceWordsReply | null {
    switch (request.type) {
      case "get":
        return this.view(request.path);
      case "set_spellings":
        this.spellings.set(request.path, request.spellings);
        return this.view(request.path);
      case "set_cleanup":
        return request.cleanup.generator_id === null ? this.view() : null;
      case "clean":
        return null;
    }
  }

  private view(path?: string): VoiceWordsReply {
    return {
      type: "voice_words",
      view: {
        spellings: (path && this.spellings.get(path)) || [],
        cleanup: { generator_id: null, model: null },
      },
    };
  }
}
