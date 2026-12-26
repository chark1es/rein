import type { ProtoError } from "@/gen";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";

import { AttachmentUploader, describeUploadFailure } from "../attachments/upload";
import { getLocalSpeech } from "../localSpeech/store";
import { toSpeechWav } from "../localSpeech/wav";
import { MAX_DICTATION_BYTES } from "./dictationStore";
import {
  type DictationEngine,
  markBrowserSpeechBroken,
  type SpeechRecognitionLike,
  speechRecognitionCtor,
} from "./engine";

/** Longest a recording may run; T3 Code stops at the same mark. */
export const MAX_RECORDING_MS = 5 * 60 * 1000;

/**
 * How long the client waits for the host's transcript: the host gives the
 * provider one 120 s deadline for the whole call, plus a little for reading
 * and deleting the recording, so a slow provider's text still arrives.
 */
export const HOST_TRANSCRIBE_TIMEOUT_MS = 130_000;

export type DictationPhase = "starting" | "listening" | "transcribing";

export type DictationFailure =
  /** The person or the OS refused the microphone. */
  | { kind: "permission" }
  /** This device has no microphone to record from. */
  | { kind: "noMicrophone" }
  /** The recording stopped by itself (the microphone went away). */
  | { kind: "interrupted" }
  /** The browser's speech service did not answer. */
  | { kind: "service" }
  /**
   * The host could not transcribe; its own words say why. `recording` is
   * what was recorded, kept so it can be sent again (Try again) without
   * recording it again, only for a failure that may pass (a timeout, a lost
   * connection, a provider or server error); `null` when sending it again
   * cannot help (it was empty, too large, or the settings or key are wrong).
   */
  | { kind: "host"; message: string; hint: string | null; recording: Blob | null }
  /** The recording is larger than the host transcribes; nothing is kept. */
  | { kind: "tooLarge" }
  /**
   * The connection went away while a finished recording was on its way to
   * the host: it is kept so it can be sent again once the host is back.
   */
  | { kind: "disconnected"; recording: Blob };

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
  /**
   * The connection went away. A recording still being made is discarded;
   * one already finished and on its way to the host fails as
   * `disconnected`, keeping the audio, instead of being lost.
   */
  suspend: () => void;
};

/**
 * Whether a failed transcription may succeed if the same recording is sent
 * again: the request timed out or the connection dropped (a client-side
 * error other than sign-in), or the host or its provider failed (`internal`,
 * `rate_limited`, `origin_unavailable`, `delivery_unclear`). Settings and
 * key problems (`unsupported`, `not_found`, `invalid_request`,
 * `unauthorized`, `forbidden`) fail the same way again.
 */
export function transientTranscribeError(error: ProtoError): boolean {
  const client = clientSource(error);
  if (client) {
    return !["unauthorized", "forbidden", "sessionExpired", "relaySignedOut", "notPaired"].includes(
      client.kind,
    );
  }
  return ["internal", "rate_limited", "origin_unavailable", "delivery_unclear"].includes(
    error.code,
  );
}

/**
 * Starts a session on `engine`. Callbacks stop once it finishes or is
 * discarded. `path` is the folder it is dictated for: the host tells its
 * speech model that project's spellings (ADR-276).
 */
export function startDictation(
  engine: DictationEngine,
  language: string,
  callbacks: DictationCallbacks,
  path: string | null = null,
): DictationSession {
  return engine === "browser"
    ? startBrowserSession(language, callbacks)
    : startHostSession(callbacks, path);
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
    return { finish: () => undefined, discard: () => out.end(), suspend: () => out.end() };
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
    } else if (event.error === "audio-capture") {
      out.fail({ kind: "noMicrophone" });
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
    // The browser's own service has no host connection to lose.
    suspend() {},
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

/** Why `getUserMedia` refused: no microphone at all, or no permission. */
export function microphoneFailure(error: unknown): DictationFailure {
  const name = error instanceof Error || error instanceof DOMException ? error.name : "";
  return name === "NotFoundError" || name === "OverconstrainedError" || name === "NotReadableError"
    ? { kind: "noMicrophone" }
    : { kind: "permission" };
}

/** Asks the host to delete a recording nobody will transcribe. */
function discardOnHost(blob: string): void {
  void getClient()
    .request({ type: "discard_recording", blob })
    .catch(() => undefined);
}

/** Uploads `recording` and asks the host to transcribe it. */
async function transcribeOnHost(
  recording: Blob,
  path: string | null,
  out: ReturnType<typeof guard>,
  onUploader: (uploader: AttachmentUploader) => void,
): Promise<void> {
  out.phase("transcribing");
  if (recording.size === 0) {
    out.text("");
    return;
  }
  if (recording.size > MAX_DICTATION_BYTES) {
    // The host refuses it every time: neither uploaded nor kept.
    out.fail({ kind: "tooLarge" });
    return;
  }
  let audio = recording;
  if (getLocalSpeech().view?.selected) {
    // The host's own speech model reads only WAV.
    try {
      audio = await toSpeechWav(recording);
    } catch {
      out.fail({
        kind: "host",
        message: i18n.t("composer:dictation.unreadable"),
        hint: null,
        recording: null,
      });
      return;
    }
    if (out.over) return;
    if (audio.size > MAX_DICTATION_BYTES) {
      // WAV is not compressed, so a small recording can grow past the limit.
      out.fail({ kind: "tooLarge" });
      return;
    }
  }
  const type = audio.type || "audio/webm";
  const extension =
    ["wav", "mp4", "ogg"].find((candidate) => type.includes(candidate)) ?? "webm";
  const file = new File([audio], `dictation.${extension}`, { type });
  const client = getClient();
  const uploader = new AttachmentUploader(client, file);
  onUploader(uploader);
  try {
    const blob = await uploader.start();
    if (out.over) {
      // Discarded while the upload was finishing: the host has the
      // recording now and nothing will ask it to transcribe, so tell it to
      // delete it rather than leave it for the daily sweep.
      if (blob) discardOnHost(blob.id);
      return;
    }
    if (!blob) {
      const failure = uploader.getSnapshot().failure;
      const described = failure ? describeUploadFailure(failure, file.name) : null;
      // An upload refused for its size or name fails the same way again;
      // one that broke on the way (a lost connection, an unanswered chunk)
      // may not.
      const hopeless = failure != null && failure.kind !== "error";
      out.fail({
        kind: "host",
        message: described?.message ?? "",
        hint: described?.hint ?? null,
        recording: hopeless ? null : recording,
      });
      return;
    }
    const response = await client.request(
      { type: "transcribe_audio", blob: blob.id, ...(path ? { path } : {}) },
      { timeoutMs: HOST_TRANSCRIBE_TIMEOUT_MS },
    );
    out.text(response.type === "transcription" ? response.text : "");
  } catch (error) {
    // The host deletes its copy whether or not the provider answered, so a
    // retry uploads this one again.
    const proto = toProtoError(error);
    out.fail({
      kind: "host",
      message: proto.message,
      hint: proto.hint ?? null,
      recording: transientTranscribeError(proto) ? recording : null,
    });
  }
}

/**
 * Sends a recording whose transcription failed to the host again, without
 * recording anything. Callbacks behave as for a recording session that has
 * just been stopped.
 */
export function retryTranscription(
  recording: Blob,
  callbacks: DictationCallbacks,
  path: string | null = null,
): DictationSession {
  const out = guard(callbacks);
  const upload: { current: AttachmentUploader | null } = { current: null };
  void transcribeOnHost(recording, path, out, (started) => {
    upload.current = started;
  });
  return {
    finish: () => undefined,
    discard() {
      out.end();
      upload.current?.cancel();
    },
    suspend() {
      upload.current?.cancel();
      out.fail({ kind: "disconnected", recording });
    },
  };
}

function startHostSession(
  callbacks: DictationCallbacks,
  path: string | null,
): DictationSession {
  const out = guard(callbacks);
  let stream: MediaStream | null = null;
  let recorder: MediaRecorder | null = null;
  let uploader: AttachmentUploader | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let stopRequested = false;
  /** The finished recording, once it is on its way to the host. */
  let finished: Blob | null = null;
  const chunks: Blob[] = [];

  const release = () => {
    if (timer) clearTimeout(timer);
    for (const track of stream?.getTracks() ?? []) track.stop();
    stream = null;
  };

  const transcribe = (recording: Blob) => {
    finished = recording;
    return transcribeOnHost(recording, path, out, (started) => {
      uploader = started;
    });
  };

  const stop = () => {
    if (stopRequested) return;
    stopRequested = true;
    if (recorder && recorder.state !== "inactive") recorder.stop();
    else release();
  };

  // The recorder failed, or stopped without being asked (the microphone was
  // unplugged, the OS took it): a part-recording is never sent as if the
  // person had finished; the session ends with a message instead.
  const interrupted = () => {
    release();
    out.fail({ kind: "interrupted" });
  };

  void (async () => {
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch (error) {
      out.fail(microphoneFailure(error));
      return;
    }
    if (out.over) {
      release();
      return;
    }
    if (stopRequested) {
      // Stopped before the microphone opened: nothing was said.
      release();
      out.text("");
      return;
    }
    const mimeType = recordingMimeType();
    let active: MediaRecorder;
    try {
      active = mimeType ? new MediaRecorder(stream, { mimeType }) : new MediaRecorder(stream);
    } catch {
      // The encoder was refused: nothing can be recorded on this device.
      release();
      out.fail({ kind: "service" });
      return;
    }
    recorder = active;
    active.ondataavailable = (event) => {
      if (event.data.size > 0) chunks.push(event.data);
    };
    active.onerror = () => {
      if (out.over) return;
      // Ends the session first, so the stop event that follows sends nothing.
      interrupted();
      if (active.state !== "inactive") {
        try {
          active.stop();
        } catch {
          // Already stopped.
        }
      }
    };
    active.onstop = () => {
      const type = active.mimeType || mimeType || "audio/webm";
      release();
      if (out.over) return;
      if (!stopRequested) {
        interrupted();
        return;
      }
      void transcribe(new Blob(chunks, { type }));
    };
    try {
      active.start(1000);
    } catch {
      // The microphone went away, or the encoder refused to start.
      recorder = null;
      release();
      out.fail({ kind: "service" });
      return;
    }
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
    suspend() {
      const recording = finished;
      if (!recording) {
        // Still recording: nothing finished to keep; stop cleanly.
        out.end();
        stop();
        release();
        return;
      }
      uploader?.cancel();
      out.fail({ kind: "disconnected", recording });
    },
  };
}
