import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";

import { AttachmentUploader, describeUploadFailure } from "../attachments/upload";
import {
  type DictationEngine,
  markBrowserSpeechBroken,
  type SpeechRecognitionLike,
  speechRecognitionCtor,
} from "./engine";

/** Longest a recording may run; T3 Code stops at the same mark. */
export const MAX_RECORDING_MS = 5 * 60 * 1000;

export type DictationPhase = "starting" | "listening" | "transcribing";

export type DictationFailure =
  /** The person or the OS refused the microphone. */
  | { kind: "permission" }
  /** The browser's speech service did not answer. */
  | { kind: "service" }
  /** The host could not transcribe; its own words say why. */
  | { kind: "host"; message: string; hint: string | null };

export type DictationCallbacks = {
  onPhase: (phase: DictationPhase) => void;
  /** The finished transcript; empty when nothing was said. */
  onText: (text: string) => void;
  onFailure: (failure: DictationFailure) => void;
};

/** One recording, from the press to the transcript. */
export type DictationSession = {
  /** Stops listening and delivers the text. */
  finish: () => void;
  /** Stops at once and delivers nothing. */
  discard: () => void;
};

/** Starts a session on `engine`. Callbacks stop once it finishes or is discarded. */
export function startDictation(
  engine: DictationEngine,
  language: string,
  callbacks: DictationCallbacks,
): DictationSession {
  return engine === "browser"
    ? startBrowserSession(language, callbacks)
    : startHostSession(callbacks);
}

function guard(callbacks: DictationCallbacks) {
  let over = false;
  return {
    get over() {
      return over;
    },
    end() {
      over = true;
    },
    phase(phase: DictationPhase) {
      if (!over) callbacks.onPhase(phase);
    },
    text(text: string) {
      if (over) return;
      over = true;
      callbacks.onText(text);
    },
    fail(failure: DictationFailure) {
      if (over) return;
      over = true;
      callbacks.onFailure(failure);
    },
  };
}

function startBrowserSession(language: string, callbacks: DictationCallbacks): DictationSession {
  const out = guard(callbacks);
  const Ctor = speechRecognitionCtor();
  if (!Ctor) {
    queueMicrotask(() => out.fail({ kind: "service" }));
    return { finish: () => undefined, discard: () => out.end() };
  }
  const recognition: SpeechRecognitionLike = new Ctor();
  recognition.lang = language;
  recognition.continuous = true;
  recognition.interimResults = true;
  const finals: string[] = [];
  let interim = "";
  let timer: ReturnType<typeof setTimeout> | null = null;
  const words = () =>
    [...finals, interim]
      .map((part) => part.trim())
      .filter(Boolean)
      .join(" ");

  recognition.onresult = (event) => {
    interim = "";
    for (let index = event.resultIndex; index < event.results.length; index += 1) {
      const result = event.results[index];
      if (!result) continue;
      if (result.isFinal) finals.push(result[0].transcript);
      else interim += result[0].transcript;
    }
    out.phase("listening");
  };
  recognition.onerror = (event) => {
    if (event.error === "not-allowed" || event.error === "service-not-allowed") {
      out.fail({ kind: "permission" });
    } else if (event.error === "network" || event.error === "language-not-supported") {
      // The page has the API but nothing answers it; Auto moves on to the
      // host for the rest of this session.
      markBrowserSpeechBroken();
      out.fail({ kind: "service" });
    }
    // "no-speech" and "aborted" end the session through onend.
  };
  recognition.onend = () => {
    if (timer) clearTimeout(timer);
    out.text(words());
  };
  try {
    recognition.start();
    out.phase("listening");
  } catch {
    queueMicrotask(() => out.fail({ kind: "service" }));
  }
  timer = setTimeout(() => {
    out.phase("transcribing");
    recognition.stop();
  }, MAX_RECORDING_MS);
  return {
    finish() {
      if (out.over) return;
      out.phase("transcribing");
      recognition.stop();
    },
    discard() {
      if (timer) clearTimeout(timer);
      out.end();
      recognition.abort();
    },
  };
}

/** The first type this recorder can write that a transcription endpoint reads. */
export function recordingMimeType(
  isTypeSupported: (type: string) => boolean = (type) =>
    typeof MediaRecorder !== "undefined" && MediaRecorder.isTypeSupported(type),
): string | null {
  for (const type of [
    "audio/webm;codecs=opus",
    "audio/webm",
    "audio/mp4",
    "audio/ogg;codecs=opus",
  ]) {
    if (isTypeSupported(type)) return type;
  }
  return null;
}

function startHostSession(callbacks: DictationCallbacks): DictationSession {
  const out = guard(callbacks);
  let stream: MediaStream | null = null;
  let recorder: MediaRecorder | null = null;
  let uploader: AttachmentUploader | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let stopRequested = false;
  const chunks: Blob[] = [];

  const release = () => {
    if (timer) clearTimeout(timer);
    for (const track of stream?.getTracks() ?? []) track.stop();
    stream = null;
  };

  const transcribe = async (recording: Blob) => {
    out.phase("transcribing");
    if (recording.size === 0) {
      out.text("");
      return;
    }
    const type = recording.type || "audio/webm";
    const extension = type.includes("mp4") ? "mp4" : type.includes("ogg") ? "ogg" : "webm";
    const file = new File([recording], `dictation.${extension}`, { type });
    const client = getClient();
    uploader = new AttachmentUploader(client, file);
    try {
      const blob = await uploader.start();
      if (out.over) return;
      if (!blob) {
        const failure = uploader.getSnapshot().failure;
        const described = failure ? describeUploadFailure(failure, file.name) : null;
        out.fail({
          kind: "host",
          message: described?.message ?? "",
          hint: described?.hint ?? null,
        });
        return;
      }
      const response = await client.request(
        { type: "transcribe_audio", blob: blob.id },
        // The host waits up to two minutes on the provider.
        { timeoutMs: 130_000 },
      );
      out.text(response.type === "transcription" ? response.text : "");
    } catch (error) {
      const proto = toProtoError(error);
      out.fail({ kind: "host", message: proto.message, hint: proto.hint ?? null });
    }
  };

  const stop = () => {
    if (stopRequested) return;
    stopRequested = true;
    if (recorder && recorder.state !== "inactive") recorder.stop();
    else release();
  };

  void (async () => {
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch {
      out.fail({ kind: "permission" });
      return;
    }
    if (out.over || stopRequested) {
      release();
      return;
    }
    const mimeType = recordingMimeType();
    recorder = mimeType ? new MediaRecorder(stream, { mimeType }) : new MediaRecorder(stream);
    recorder.ondataavailable = (event) => {
      if (event.data.size > 0) chunks.push(event.data);
    };
    recorder.onstop = () => {
      const type = recorder?.mimeType || mimeType || "audio/webm";
      release();
      if (out.over) return;
      void transcribe(new Blob(chunks, { type }));
    };
    recorder.start(1000);
    out.phase("listening");
    timer = setTimeout(stop, MAX_RECORDING_MS);
  })();

  return {
    finish() {
      if (out.over) return;
      out.phase("transcribing");
      stop();
    },
    discard() {
      out.end();
      uploader?.cancel();
      stop();
      release();
    },
  };
}
