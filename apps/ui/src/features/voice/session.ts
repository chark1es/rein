import type { ProtoError } from "@/gen";
import { clientProto, clientSource, toProtoError } from "@/lib/client/errors";
import { clientOwner } from "@/lib/keptHost";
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

/**
 * Longest a recording may run. The host's whole call to the provider has
 * 120 s, and some transcription models refuse audio over about 23 minutes.
 */
export const MAX_RECORDING_MS = 20 * 60 * 1000;

/** What a second of the WAV a local speech model reads takes: 16 kHz, 16 bits, one channel. */
const LOCAL_SPEECH_BYTES_PER_SECOND = 32_000;

/** Plenty for speech, and far under the host's size limit at the longest length. */
const AUDIO_BITS_PER_SECOND = 32_000;

/** Stops this far under the host's limit: the last second and the file's end still come. */
const SIZE_MARGIN = 512 * 1024;

/**
 * Longest a recording for a local speech model may run. It is sent as WAV,
 * which is not compressed, so it meets the host's size limit sooner: past it
 * everything that was said would be refused.
 */
export const MAX_LOCAL_RECORDING_MS =
  Math.floor((MAX_DICTATION_BYTES - SIZE_MARGIN) / LOCAL_SPEECH_BYTES_PER_SECOND) * 1000;

/**
 * How long the microphone may be muted before the recording ends. Systems mute
 * it for a moment when it opens or changes hands.
 */
export const MUTED_GRACE_MS = 1_000;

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
  /**
   * The recording stopped by itself (the microphone went away). `recording`
   * is what came before that, kept for Try again; `null` when nothing did.
   */
  | { kind: "interrupted"; recording: Blob | null }
  /** The microphone was muted all along: only silence came. */
  | { kind: "muted" }
  /** The browser's speech service did not answer. */
  | { kind: "service" }
  /**
   * The host could not transcribe; its own words say why. `recording` is
   * what was recorded, kept so it can be sent again (Try again) without
   * recording it again. A timeout, lost connection, provider error or
   * settings conflict can be retried. The recording is `null` when another
   * attempt cannot help, for example if the audio was empty or too large.
   */
  | {
      kind: "host";
      message: string;
      hint: string | null;
      recording: Blob | null;
      conflict?: boolean;
    }
  /** The recording is larger than the host transcribes; nothing is kept. */
  | { kind: "tooLarge" }
  | { kind: "unreadable" }
  /**
   * The connection went away while a finished recording was on its way to
   * the host: it is kept so it can be sent again once the host is back.
   */
  | { kind: "disconnected"; recording: Blob };

/** Why a session ended before the person stopped it, with words to show for it. */
export type DictationCut =
  /** It reached its longest length or its largest size. */
  | "limit"
  /** The system or a hardware switch muted the microphone. */
  | "muted"
  /** The browser's speech service stopped answering. */
  | "interrupted";

export type DictationCallbacks = {
  onPhase: (phase: DictationPhase) => void;
  /** The finished transcript; empty when nothing was said. */
  onText: (text: string) => void;
  onFailure: (failure: DictationFailure) => void;
  /** The session ended early: what was said until then is delivered, later words were not heard. */
  onCut?: (why: DictationCut) => void;
};

/** One recording, from the press to the transcript. */
export type DictationSession = {
  /** Stops listening and delivers the text. */
  finish: () => void;
  /** Stops at once and delivers nothing. */
  discard: () => void;
  /**
   * The host is out of reach. One already finished and on its way there fails
   * as `disconnected`, keeping the audio, instead of being lost. One still
   * being made goes on: it needs the host only once it is stopped.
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
    // A restarted daemon expires the transport and reconnects immediately.
    if (client.kind === "sessionExpired") return error.code === "internal";
    return !["unauthorized", "forbidden", "relaySignedOut", "notPaired"].includes(client.kind);
  }
  if (error.code === "conflict") return true; // The original destination can be restored.
  return ["internal", "rate_limited", "origin_unavailable", "delivery_unclear"].includes(
    error.code,
  );
}

/**
 * Starts a session on `engine`. Callbacks stop once it finishes or is
 * discarded. `path` is the folder it is dictated for: the host tells its
 * speech model that project's spellings (ADR-282).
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
    cut(why: DictationCut) {
      if (!over) callbacks.onCut?.(why);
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

  let waitingForAudio = true;
  const listening = () => {
    if (!waitingForAudio) return;
    waitingForAudio = false;
    out.phase("listening");
  };
  recognition.onaudiostart = listening;
  recognition.onresult = (event) => {
    listening();
    interim = "";
    for (let index = event.resultIndex; index < event.results.length; index += 1) {
      const result = event.results[index];
      if (!result) continue;
      if (result.isFinal) finals.push(result[0].transcript);
      else interim += result[0].transcript;
    }
  };
  /** The words that came before the failure are never lost with it. */
  const fail = (failure: DictationFailure) => {
    const said = words();
    if (!said) {
      out.fail(failure);
      return;
    }
    out.cut("interrupted");
    out.text(said);
  };
  recognition.onerror = (event) => {
    if (event.error === "not-allowed" || event.error === "service-not-allowed") {
      fail({ kind: "permission" });
    } else if (event.error === "audio-capture") {
      fail({ kind: "noMicrophone" });
    } else if (event.error === "network" || event.error === "language-not-supported") {
      // The page has the API but nothing answers it; Auto moves on to the
      // host for the rest of this session.
      markBrowserSpeechBroken();
      fail({ kind: "service" });
    }
    // "no-speech" and "aborted" end the session through onend.
  };
  recognition.onend = () => {
    if (timer) clearTimeout(timer);
    out.text(words());
  };
  try {
    recognition.start();
  } catch {
    queueMicrotask(() => out.fail({ kind: "service" }));
  }
  timer = setTimeout(() => {
    out.cut("limit");
    out.phase("transcribing");
    waitingForAudio = false;
    recognition.stop();
  }, MAX_RECORDING_MS);
  return {
    finish() {
      if (out.over) return;
      out.phase("transcribing");
      waitingForAudio = false;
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
function discardOnHost(client: Host, blob: string): void {
  void client.request({ type: "discard_recording", blob }).catch(() => undefined);
}

// A failed recording is retried with the same Blob. Neither switching
// computers nor changing settings can release its local-only restriction.
const localRecordings = new WeakSet<Blob>();
const recordingEpochs = new WeakMap<Blob, string>();

function localOnly(): boolean {
  const view = getLocalSpeech().view;
  return Boolean(view?.selected || view?.choice_required);
}

// A host predating destination-bound recordings can only be checked from
// this device. Keep the original view with the audio, including which
// settings this device was allowed to read. A network error is never a
// successful read, even if both requests happened to fail.
async function visible<T>(request: Promise<T>): Promise<T | null> {
  try {
    return await request;
  } catch (error) {
    if (toProtoError(error).code === "forbidden") return null;
    throw error;
  }
}

async function olderSpeechChoice(client: Host) {
  const [speech, settings, list] = await Promise.all([
    client.hasSpeechStatus ? visible(readSpeechChoice(client)) : undefined,
    visible(client.request({ type: "get_dictation_settings" })),
    visible(client.request({ type: "list_text_generators" })),
  ]);
  const view = speech?.view;
  const id = settings?.settings.generator_id;
  // With no right to see the selection, compare every visible destination.
  const endpoints = list?.generators
    .filter((row) => id === undefined || row.id === id)
    .map((row) => [row.id, row.base_url]);
  return {
    client,
    local: Boolean(view?.selected || view?.choice_required),
    choice: JSON.stringify({
      status: client.hasSpeechStatus,
      selected: view?.selected,
      required: view && Boolean(view.choice_required),
      epoch: view?.speech_epoch,
      id,
      endpoints,
    }),
  };
}

type OlderChoice = Awaited<ReturnType<typeof olderSpeechChoice>>;
const olderRecordings = new WeakMap<Blob, OlderChoice>();

async function stillChosen(
  client: Host,
  before: OlderChoice,
  recording: Blob,
  out: ReturnType<typeof guard>,
): Promise<boolean> {
  try {
    if (
      before.client === client &&
      !client.keepsSpeechLocal &&
      (!before.local || client.honorsLocalOnly) &&
      (await olderSpeechChoice(client)).choice === before.choice &&
      (!localOnly() || before.local)
    ) {
      return !out.over;
    }
    const { message, hint } = clientProto("conflict", "dictationDestinationChanged");
    out.fail({ kind: "host", message, hint, recording, conflict: true });
  } catch (error) {
    const { code, message, hint } = toProtoError(error);
    out.fail({
      kind: "host",
      message,
      hint: hint ?? null,
      recording,
      conflict: code === "conflict",
    });
  }
  return false;
}

/** The computer a recording is for: its connection, and who answered there at the press. */
type For = { client: Host; owner: string | null };
const forFront = (): For => {
  const client = getClient();
  return { client, owner: clientOwner(client) };
};

/**
 * Uploads `recording` and asks the host to transcribe it: the one it was made for, also
 * when another computer is in front by now, or answers at the same address.
 */
async function transcribeOnHost(
  { client, owner }: For,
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
  const before = olderRecordings.get(recording);
  if (!before && localOnly()) localRecordings.add(recording);
  const local = localRecordings.has(recording);
  const epoch = recordingEpochs.get(recording);
  let audio = recording;
  if (!before && !client.keepsSpeechLocal) {
    const { message, hint } = clientProto("unsupported", "localSpeechGuardUnsupported");
    out.fail({ kind: "host", message, hint, recording });
    return;
  }
  if (local) {
    // The host's own speech model reads only WAV.
    try {
      audio = await toSpeechWav(recording);
    } catch {
      out.fail({ kind: "unreadable" });
      return;
    }
    if (out.over) return;
    if (audio.size > MAX_DICTATION_BYTES) {
      // WAV is not compressed, so a small recording can grow past the limit.
      out.fail({ kind: "tooLarge" });
      return;
    }
  }
  if (before && !(await stillChosen(client, before, recording, out))) return;
  const type = audio.type || "audio/webm";
  const extension = ["wav", "mp4", "ogg"].find((candidate) => type.includes(candidate)) ?? "webm";
  const file = new File([audio], `dictation.${extension}`, { type });
  const uploader = new AttachmentUploader(
    client,
    file,
    null,
    (to) => owner === null || clientOwner(to) === owner,
  );
  onUploader(uploader);
  try {
    const blob = await uploader.start();
    if (out.over) {
      // Discarded while the upload was finishing: the host has the
      // recording now and nothing will ask it to transcribe, so tell it to
      // delete it rather than leave it for the daily sweep.
      if (blob) discardOnHost(client, blob.id);
      return;
    }
    if (!blob) {
      const { failure } = uploader.getSnapshot();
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
    // A large upload gives another device time to change the destination.
    if (before && !(await stillChosen(client, before, recording, out))) {
      discardOnHost(client, blob.id);
      return;
    }
    const response = await client.request(
      {
        type: "transcribe_audio",
        blob: blob.id,
        ...(path ? { path } : {}),
        ...(local ? { local_only: true } : {}),
        ...(epoch ? { speech_epoch: epoch } : {}),
      },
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
      ...(proto.code === "conflict" ? { conflict: true } : {}),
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
  void transcribeOnHost(forFront(), recording, path, out, (started) => {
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

/** How long a recorder that failed gets to hand over its last data. */
export const FINAL_DATA_MS = 2_000;

type Host = ReturnType<typeof getClient>;

function readSpeechChoice(client: Host) {
  return client.request({ type: "local_speech", request: { type: "status" } });
}

const prepared = new WeakMap<Host, { until: number; read: ReturnType<typeof readSpeechChoice> }>();

/** Hover and keyboard focus can start the read, never the microphone.
 * Consume it once, only for the same host. The daemon checks the returned
 * choice again when it takes the audio, including on every retry.
 */
export function prepareHostDictation() {
  const client = getClient();
  if (!client.keepsSpeechLocal || (prepared.get(client)?.until ?? 0) > Date.now()) return;
  const read = readSpeechChoice(client);
  prepared.set(client, { until: Date.now() + 2000, read });
  void read.catch(() => {
    if (prepared.get(client)?.read === read) prepared.delete(client);
  });
}

function startHostSession(callbacks: DictationCallbacks, path: string | null): DictationSession {
  const out = guard(callbacks);
  const target = forFront();
  let local = localOnly();
  let epoch: string | undefined;
  let before: OlderChoice | undefined;
  let stream: MediaStream | null = null;
  let recorder: MediaRecorder | null = null;
  let uploader: AttachmentUploader | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let mutedTimer: ReturnType<typeof setTimeout> | null = null;
  let failedTimer: ReturnType<typeof setTimeout> | null = null;
  /** The recorder failed; its last data and its stop may still come. */
  let failed = false;
  let stopRequested = false;
  /** The host was out of reach when the recording was stopped. */
  let suspended = false;
  /** The finished recording, once it is on its way to the host. */
  let finished: Blob | null = null;
  const chunks: Blob[] = [];
  let recorded = 0;
  let mimeType: string | null = null;
  /** The microphone was open at some point: there may be words to transcribe. */
  let heard = false;

  const release = () => {
    if (timer) clearTimeout(timer);
    if (mutedTimer) clearTimeout(mutedTimer);
    if (failedTimer) clearTimeout(failedTimer);
    for (const track of stream?.getTracks() ?? []) track.stop();
    stream = null;
  };

  const transcribe = (recording: Blob) => {
    finished = recording;
    if (suspended) {
      out.fail({ kind: "disconnected", recording });
      return Promise.resolve();
    }
    return transcribeOnHost(target, recording, path, out, (started) => {
      uploader = started;
    });
  };

  const stop = () => {
    if (stopRequested) return;
    stopRequested = true;
    if (recorder && recorder.state !== "inactive") recorder.stop();
    // A recorder that failed is waited for, with its own limit.
    else if (!failed) release();
  };

  /** Nothing more can be recorded: what was said so far is transcribed. */
  const cut = (why: DictationCut) => {
    if (stopRequested || failed) return;
    out.cut(why);
    out.phase("transcribing");
    stop();
  };

  const recording = () => {
    const blob = new Blob(chunks, { type: recorder?.mimeType || mimeType || "audio/webm" });
    if (before) olderRecordings.set(blob, before);
    if (local || (!before && localOnly())) localRecordings.add(blob);
    if (epoch) recordingEpochs.set(blob, epoch);
    return blob;
  };

  // The recorder failed, or stopped without being asked (the microphone was
  // unplugged, the OS took it): a part-recording is never sent as if the
  // person had finished; the session ends with a message instead, which offers
  // to send what there is.
  const interrupted = () => {
    release();
    out.fail({ kind: "interrupted", recording: recorded > 0 && heard ? recording() : null });
  };

  void (async () => {
    const { client } = target;
    try {
      if (client.keepsSpeechLocal) {
        // Consume a recent read once, before opening the microphone.
        const ready = prepared.get(client);
        prepared.delete(client);
        const { view } = await (ready && ready.until > Date.now()
          ? ready.read
          : readSpeechChoice(client));
        local ||= Boolean(view.selected || view.choice_required);
        epoch = view.speech_epoch;
      } else {
        before = await olderSpeechChoice(client);
        local ||= before.local;
      }
      if (before ? local && (!client.honorsLocalOnly || !before.local) : !epoch) {
        const { message, hint } = clientProto("unsupported", "localSpeechGuardUnsupported");
        out.fail({ kind: "host", message, hint, recording: null });
        return;
      }
    } catch (error) {
      const { message, hint } = toProtoError(error);
      out.fail({ kind: "host", message, hint: hint ?? null, recording: null });
      return;
    }
    if (out.over) return;
    if (stopRequested) {
      out.text("");
      return;
    }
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
    mimeType = recordingMimeType();
    let active: MediaRecorder;
    try {
      active = new MediaRecorder(stream, {
        ...(mimeType ? { mimeType } : {}),
        audioBitsPerSecond: AUDIO_BITS_PER_SECOND,
      });
    } catch {
      // The encoder was refused: nothing can be recorded on this device.
      release();
      out.fail({ kind: "service" });
      return;
    }
    recorder = active;
    active.ondataavailable = (event) => {
      if (event.data.size === 0) return;
      chunks.push(event.data);
      recorded += event.data.size;
      // A recorder may ignore the bit rate asked for.
      if (recorded >= MAX_DICTATION_BYTES - SIZE_MARGIN) cut("limit");
    };
    active.onerror = () => {
      if (out.over || failed) return;
      // The last words come after the error, right before the stop event,
      // which then ends the session. Not every recorder sends one.
      failed = true;
      failedTimer = setTimeout(interrupted, FINAL_DATA_MS);
      if (active.state !== "inactive") {
        try {
          active.stop();
        } catch {
          // Already stopped.
        }
      }
    };
    active.onstop = () => {
      release();
      if (out.over) return;
      if (failed || !stopRequested) {
        interrupted();
        return;
      }
      void transcribe(recording());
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
    timer = setTimeout(() => cut("limit"), local ? MAX_LOCAL_RECORDING_MS : MAX_RECORDING_MS);
    heard = stream.getTracks().some((track) => !track.muted);
    for (const track of stream.getTracks()) {
      track.onmute = () => {
        if (mutedTimer) clearTimeout(mutedTimer);
        mutedTimer = setTimeout(() => {
          if (stopRequested || failed || out.over) return;
          if (heard) {
            cut("muted");
            return;
          }
          out.fail({ kind: "muted" });
          stop();
        }, MUTED_GRACE_MS);
      };
      track.onunmute = () => {
        heard = true;
        if (mutedTimer) clearTimeout(mutedTimer);
        mutedTimer = null;
      };
      if (track.muted) track.onmute(new Event("mute"));
    }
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
      if (!finished) {
        // Stopped, with the recorder still handing over the last second:
        // that recording is kept instead of sent.
        suspended = stopRequested;
        return;
      }
      uploader?.cancel();
      out.fail({ kind: "disconnected", recording: finished });
    },
  };
}
