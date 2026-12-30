// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  toast: vi.fn((_input: { action?: { label: string; onClick: () => void } }) => "toast"),
  navigate: vi.fn(),
  keepsSpeechLocal: true,
  hasSpeechStatus: true,
  honorsLocalOnly: false,
  speech: { selected: null as string | null, speech_epoch: "start", choice_required: false },
  toSpeechWav: vi.fn<(recording: Blob) => Promise<Blob>>(),
  /** The computer in front, once it is another one than the test began with. */
  front: null as unknown,
  uploads: [] as Array<{
    client: unknown;
    mayGoTo: ((client: unknown) => boolean) | undefined;
    file: File;
    cancelled: boolean;
    resolve: (blob: { id: string } | null) => void;
  }>,
}));

vi.mock("@/lib/store/appStore", () => {
  const client = {
    request: (body: { type: string }, ...args: unknown[]) =>
      body.type === "local_speech"
        ? Promise.resolve({ view: { ...mocks.speech } })
        : mocks.request(body, ...args),
    get keepsSpeechLocal() {
      return mocks.keepsSpeechLocal;
    },
    get hasSpeechStatus() {
      return mocks.hasSpeechStatus;
    },
    get honorsLocalOnly() {
      return mocks.honorsLocalOnly;
    },
  };
  return {
    getClient: () => mocks.front ?? client,
    navigate: mocks.navigate,
    pushToast: mocks.toast,
    dismissToast: vi.fn(),
    useApp: (select: (app: unknown) => unknown) => select({ connection: { status: "offline" } }),
  };
});

vi.mock("../localSpeech/wav", () => ({ toSpeechWav: mocks.toSpeechWav }));

vi.mock("../attachments/upload", () => {
  /** An upload the test finishes by hand. */
  class FakeUploader {
    private readonly record;
    private readonly done: Promise<{ id: string } | null>;
    constructor(
      client: unknown,
      file: File,
      _prepare?: unknown,
      mayGoTo?: (client: unknown) => boolean,
    ) {
      let resolve: (blob: { id: string } | null) => void = () => undefined;
      this.done = new Promise((settle) => {
        resolve = settle;
      });
      this.record = { client, mayGoTo, file, cancelled: false, resolve };
      mocks.uploads.push(this.record);
    }
    start() {
      return this.done;
    }
    cancel() {
      this.record.cancelled = true;
    }
    getSnapshot() {
      return { failure: null };
    }
  }
  return { AttachmentUploader: FakeUploader, describeUploadFailure: () => null };
});

import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { resetLocalSpeechForTests } from "../localSpeech/store";
import { DictationButton } from "./DictationButton";
import { MAX_DICTATION_BYTES, resetHostDictationForTests } from "./dictationStore";
import {
  type DictationCallbacks,
  FINAL_DATA_MS,
  MAX_LOCAL_RECORDING_MS,
  MAX_RECORDING_MS,
  microphoneFailure,
  retryTranscription,
  startDictation,
  transientTranscribeError,
} from "./session";

await ensureNamespaces(["composer", "shell"]);

class FakeTrack {
  stopped = false;
  muted = false;
  onmute: ((event: Event) => void) | null = null;
  onunmute: ((event: Event) => void) | null = null;
  stop() {
    this.stopped = true;
  }
}

/** A MediaRecorder the test drives: data, errors and stops on demand. */
class FakeRecorder {
  static last: FakeRecorder | null = null;
  static isTypeSupported = () => true;
  state: "inactive" | "recording" = "inactive";
  mimeType = "audio/webm";
  ondataavailable: ((event: { data: Blob }) => void) | null = null;
  onstop: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(readonly stream: unknown) {
    FakeRecorder.last = this;
  }
  start() {
    this.state = "recording";
  }
  stop() {
    if (this.state === "inactive") return;
    this.state = "inactive";
    this.ondataavailable?.({ data: new Blob(["audio"], { type: "audio/webm" }) });
    this.onstop?.();
  }
}

let tracks: FakeTrack[] = [];
let getUserMedia: ReturnType<typeof vi.fn>;

function callbacks() {
  return {
    onPhase: vi.fn(),
    onText: vi.fn(),
    onFailure: vi.fn(),
  } satisfies DictationCallbacks;
}

/** Lets queued promise callbacks run. */
async function settle() {
  for (let index = 0; index < 5; index += 1) await Promise.resolve();
}

beforeEach(() => {
  tracks = [new FakeTrack()];
  getUserMedia = vi.fn(async () => ({ getTracks: () => tracks }));
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: { getUserMedia },
  });
  (globalThis as { MediaRecorder?: unknown }).MediaRecorder = FakeRecorder;
  FakeRecorder.last = null;
  mocks.request.mockReset();
  mocks.keepsSpeechLocal = true;
  mocks.hasSpeechStatus = true;
  mocks.honorsLocalOnly = false;
  mocks.speech = { selected: null, speech_epoch: "start", choice_required: false };
  mocks.request.mockResolvedValue({ type: "ack" });
  mocks.toSpeechWav.mockReset();
  mocks.uploads.length = 0;
  mocks.front = null;
});

afterEach(() => {
  cleanup();
  resetHostDictationForTests();
  resetLocalSpeechForTests();
  delete (globalThis as { MediaRecorder?: unknown }).MediaRecorder;
});

describe("dictation on a host without destination checks", () => {
  let id: string;
  let address: string;
  let hidden: boolean;

  beforeEach(() => {
    mocks.keepsSpeechLocal = false;
    id = "one";
    address = "http://localhost:9000";
    hidden = false;
    mocks.request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "get_dictation_settings") return { settings: { generator_id: id } };
      if (body.type === "list_text_generators") {
        if (hidden)
          throw new ReinRequestError({ code: "forbidden", message: "denied", hint: null });
        return { generators: [{ id, base_url: address }] };
      }
      return { type: "transcription", text: "heard" };
    });
  });

  async function ready() {
    await settle();
    await settle();
  }

  it.each([true, false])(
    "still works with unchanged settings (address hidden: %s)",
    async (hide) => {
      mocks.hasSpeechStatus = false;
      hidden = hide;
      const out = callbacks();
      const session = startDictation("host", "en", out);
      await ready();
      session.finish();
      await ready();
      mocks.uploads[0]?.resolve({ id: "audio" });
      await ready();
      expect(out.onText).toHaveBeenCalledWith("heard");
      expect(mocks.request).toHaveBeenCalledWith(
        { type: "transcribe_audio", blob: "audio" },
        expect.anything(),
      );
    },
  );

  it.each(["selected", "required"])("refuses an unguarded local choice (%s)", async (choice) => {
    if (choice === "selected") mocks.speech.selected = "tiny";
    else mocks.speech.choice_required = true;
    const out = callbacks();
    startDictation("host", "en", out);
    await ready();
    expect(out.onFailure).toHaveBeenCalledOnce();
    expect(getUserMedia).not.toHaveBeenCalled();
  });

  it.each(["service", "address", "local", "rights"])(
    "keeps the recording and checks the original %s again on retry",
    async (change) => {
      const out = callbacks();
      const session = startDictation("host", "en", out);
      await ready();
      if (change === "service") id = "two";
      if (change === "address") address = "https://another.example";
      if (change === "local") mocks.speech.selected = "tiny";
      if (change === "rights") hidden = true;
      session.finish();
      await ready();
      const failure = out.onFailure.mock.calls[0]?.[0];
      expect(failure?.message).toContain("dictation service");
      expect(failure?.conflict).toBe(true);
      expect(failure?.recording).toBeInstanceOf(Blob);
      const again = callbacks();
      retryTranscription(failure.recording, again);
      await ready();
      expect(again.onFailure.mock.calls[0]?.[0].recording).toBe(failure.recording);
      expect(mocks.uploads).toHaveLength(0);
    },
  );

  it("keeps an older host's audio through Voice settings and retries at the original address", async () => {
    resetHostDictationForTests({
      loaded: true,
      settings: { generator_id: id, model: "speech", language: "en" },
    });
    const onChange = vi.fn();
    const composer = () =>
      render(
        createElement(DictationButton, {
          scope: "host/a",
          disabled: false,
          active: true,
          target: { current: document.createElement("textarea") },
          onChange,
        }),
      );
    const view = composer();
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    await act(ready);
    const original = address;
    address = "https://another.example";
    fireEvent.click(screen.getByRole("button", { name: "Stop and transcribe" }));
    await act(ready);
    expect(mocks.uploads).toHaveLength(0);
    const action = mocks.toast.mock.calls.at(-1)?.[0].action;
    expect(action?.label).toBe("Voice settings");
    act(() => action?.onClick());
    expect(mocks.navigate).toHaveBeenCalledWith(
      expect.objectContaining({ path: "/settings/voice" }),
    );
    view.unmount();
    address = original;
    composer();
    fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    await act(ready);
    expect(mocks.uploads).toHaveLength(1);
    expect(getUserMedia).toHaveBeenCalledOnce();
    mocks.uploads[0]?.resolve({ id: "audio" });
    await act(ready);
    expect(onChange).toHaveBeenCalledWith("heard");
  });

  it("checks again after a slow upload and discards the host copy if the address changed", async () => {
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await ready();
    session.finish();
    await ready();
    address = "https://another.example";
    mocks.uploads[0]?.resolve({ id: "audio" });
    await ready();
    expect(mocks.request).toHaveBeenCalledWith({ type: "discard_recording", blob: "audio" });
    expect(out.onFailure.mock.calls[0]?.[0].recording).toBeInstanceOf(Blob);
    expect(out.onFailure.mock.calls[0]?.[0].conflict).toBe(true);
    expect(out.onText).not.toHaveBeenCalled();
  });
});

describe("a recording in the making", () => {
  afterEach(() => vi.useRealTimers());

  it("transcribes what was said before the microphone was muted, and says so", async () => {
    vi.useFakeTimers();
    mocks.request.mockResolvedValue({ type: "transcription", text: "ship it" });
    const out = { ...callbacks(), onCut: vi.fn() };
    startDictation("host", "en", out);
    await settle();
    const [track] = tracks;
    // A moment of silence while the system hands the microphone over.
    track?.onmute?.(new Event("mute"));
    vi.advanceTimersByTime(500);
    track?.onunmute?.(new Event("unmute"));
    vi.advanceTimersByTime(5_000);
    expect(out.onCut).not.toHaveBeenCalled();
    expect(FakeRecorder.last?.state).toBe("recording");

    FakeRecorder.last?.ondataavailable?.({ data: new Blob(["ten minutes, "]) });
    track?.onmute?.(new Event("mute"));
    vi.advanceTimersByTime(1_100);
    expect(out.onCut).toHaveBeenCalledExactlyOnceWith("muted");
    expect(out.onPhase).toHaveBeenLastCalledWith("transcribing");
    expect(track?.stopped).toBe(true);
    await settle();
    expect(mocks.uploads).toHaveLength(1);
    mocks.uploads[0]?.resolve({ id: "blob-recording" });
    await settle();
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("ship it");
    expect(out.onFailure).not.toHaveBeenCalled();
    vi.useRealTimers();
    expect(await mocks.uploads[0]?.file.text()).toBe("ten minutes, audio");
  });

  it("keeps a muted recording the host could not transcribe", async () => {
    vi.useFakeTimers();
    mocks.request.mockRejectedValueOnce(new Error("the relay connection dropped"));
    const out = callbacks();
    startDictation("host", "en", out);
    await settle();
    tracks[0]?.onmute?.(new Event("mute"));
    vi.advanceTimersByTime(1_100);
    await settle();
    mocks.uploads[0]?.resolve({ id: "blob-recording" });
    await settle();
    vi.useRealTimers();
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind === "host" ? await failure.recording?.text() : null).toBe("audio");
  });

  it("ends with a reason, sending nothing, for a microphone muted from the start", async () => {
    vi.useFakeTimers();
    const [track] = tracks;
    if (track) track.muted = true;
    const out = callbacks();
    startDictation("host", "en", out);
    await settle();
    vi.advanceTimersByTime(1_100);
    expect(out.onFailure).toHaveBeenCalledWith({ kind: "muted" });
    expect(track?.stopped).toBe(true);
    await settle();
    expect(mocks.uploads).toHaveLength(0);
  });

  it("transcribes the words between two mutes", async () => {
    vi.useFakeTimers();
    const [track] = tracks;
    if (track) track.muted = true;
    const out = { ...callbacks(), onCut: vi.fn() };
    startDictation("host", "en", out);
    await settle();
    track?.onunmute?.(new Event("unmute"));
    vi.advanceTimersByTime(60_000);
    track?.onmute?.(new Event("mute"));
    vi.advanceTimersByTime(1_100);
    await settle();
    expect(out.onCut).toHaveBeenCalledExactlyOnceWith("muted");
    expect(mocks.uploads).toHaveLength(1);
  });

  it("goes on while the host is away, and is kept if it still is when stopped", async () => {
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.suspend();
    expect(FakeRecorder.last?.state).toBe("recording");
    expect(out.onFailure).not.toHaveBeenCalled();

    // The recorder hands the last second over after the button's effect ran.
    const recorder = FakeRecorder.last;
    const stop = recorder?.stop.bind(recorder);
    if (recorder) recorder.stop = () => undefined;
    session.finish();
    session.suspend();
    stop?.();
    await settle();
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind).toBe("disconnected");
    expect(mocks.uploads).toHaveLength(0);
  });

  it("transcribes what it has at its longest, and says so", async () => {
    vi.useFakeTimers();
    const out = { ...callbacks(), onCut: vi.fn() };
    startDictation("host", "en", out);
    await settle();
    vi.advanceTimersByTime(MAX_RECORDING_MS);
    await settle();
    expect(out.onCut).toHaveBeenCalledExactlyOnceWith("limit");
    expect(mocks.uploads).toHaveLength(1);
  });

  it("stops a recording for a local model before its WAV is too large to send", async () => {
    vi.useFakeTimers();
    resetLocalSpeechForTests({ view: { selected: "small" } as never });
    mocks.toSpeechWav.mockResolvedValueOnce(new Blob(["wav"], { type: "audio/wav" }));
    // 16 kHz, 16 bits, one channel, as the WAV is sent.
    expect((MAX_LOCAL_RECORDING_MS / 1000) * 32_000).toBeLessThan(MAX_DICTATION_BYTES);
    const out = { ...callbacks(), onCut: vi.fn() };
    startDictation("host", "en", out);
    await settle();
    vi.advanceTimersByTime(MAX_LOCAL_RECORDING_MS - 1);
    expect(out.onCut).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    await settle();
    expect(out.onCut).toHaveBeenCalledExactlyOnceWith("limit");
  });

  it("stops just under the size the host takes", async () => {
    const out = { ...callbacks(), onCut: vi.fn() };
    startDictation("host", "en", out);
    await settle();
    const data = new Blob([new Uint8Array(MAX_DICTATION_BYTES - 1024)], { type: "audio/webm" });
    FakeRecorder.last?.ondataavailable?.({ data });
    await settle();
    expect(out.onCut).toHaveBeenCalledExactlyOnceWith("limit");
    expect(mocks.uploads).toHaveLength(1);
    expect(mocks.uploads[0]?.file.size).toBeLessThanOrEqual(MAX_DICTATION_BYTES);
  });

  it("does not report a limit for one the person stopped", async () => {
    vi.useFakeTimers();
    const out = { ...callbacks(), onCut: vi.fn() };
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    vi.advanceTimersByTime(MAX_RECORDING_MS);
    expect(out.onCut).not.toHaveBeenCalled();
  });
});

describe("a recording the host transcribes", () => {
  it("tells the host to delete a recording discarded as its upload finished", async () => {
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    await settle();
    expect(mocks.uploads).toHaveLength(1);

    // Esc lands while the commit is on its way; the host still gets the blob.
    session.discard();
    mocks.uploads[0]?.resolve({ id: "blob-recording" });
    await settle();

    expect(mocks.request).toHaveBeenCalledWith({
      type: "discard_recording",
      blob: "blob-recording",
    });
    expect(mocks.request).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: "transcribe_audio" }),
      expect.anything(),
    );
    expect(out.onText).not.toHaveBeenCalled();
    expect(tracks[0]?.stopped).toBe(true);
  });

  it("uses the host choice before recording even if the cached generator looks unchanged", async () => {
    mocks.speech = { ...mocks.speech, selected: "tiny", speech_epoch: "local" };
    mocks.toSpeechWav.mockResolvedValue(new Blob(["wav"], { type: "audio/wav" }));
    const session = startDictation("host", "en", callbacks());
    await settle();
    mocks.speech = { ...mocks.speech, selected: null, speech_epoch: "after" };
    session.finish();
    await settle();
    mocks.uploads[0]?.resolve({ id: "recording" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith(
      { type: "transcribe_audio", blob: "recording", local_only: true, speech_epoch: "local" },
      expect.anything(),
    );
  });

  it("names the folder it was dictated for, so its spellings go along", async () => {
    mocks.request.mockResolvedValue({ type: "transcription", text: "ship it" });
    const session = startDictation("host", "en", callbacks(), "/srv/api");
    await settle();
    session.finish();
    await settle();
    mocks.uploads[0]?.resolve({ id: "blob-recording" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith(
      { type: "transcribe_audio", speech_epoch: "start", blob: "blob-recording", path: "/srv/api" },
      expect.anything(),
    );
  });

  it("transcribes with a wait a little longer than the host's own deadline", async () => {
    mocks.request.mockResolvedValue({ type: "transcription", text: "ship it" });
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    await settle();
    mocks.uploads[0]?.resolve({ id: "blob-recording" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith(
      { type: "transcribe_audio", speech_epoch: "start", blob: "blob-recording" },
      { timeoutMs: 130_000 },
    );
    expect(out.onText).toHaveBeenCalledWith("ship it");
  });

  it("sends a recording to the computer it was made on, whichever is in front by its end", async () => {
    let answering = "paired:a";
    setKeptHosts({ ofClient: () => answering } as unknown as KeptHosts);
    mocks.request.mockResolvedValue({ type: "transcription", text: "for the first" });
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    const other = vi.fn(async (_body: { type: string }) => ({ type: "ack" }));
    mocks.front = { request: other, keepsSpeechLocal: true, hasSpeechStatus: true };
    session.finish();
    await settle();
    const [upload] = mocks.uploads;
    expect(upload?.client).not.toBe(mocks.front);
    // Nor to one that took over its address meanwhile.
    expect(upload?.mayGoTo?.(upload.client)).toBe(true);
    answering = "paired:b";
    expect(upload?.mayGoTo?.(upload.client)).toBe(false);
    answering = "paired:a";
    upload?.resolve({ id: "blob-recording" });
    await settle();
    expect(other.mock.calls.map(([body]) => body.type)).not.toContain("transcribe_audio");
    expect(out.onText).toHaveBeenCalledWith("for the first");
    setKeptHosts(null);
  });

  it("keeps a recording the host failed to transcribe, and Try again sends the same audio", async () => {
    mocks.request.mockRejectedValueOnce(new Error("the relay connection dropped"));
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    await settle();
    mocks.uploads[0]?.resolve({ id: "blob-first" });
    await settle();
    expect(out.onText).not.toHaveBeenCalled();
    expect(out.onFailure).toHaveBeenCalledTimes(1);
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind).toBe("host");
    const recording = failure?.kind === "host" ? failure.recording : null;
    expect(recording).toBeInstanceOf(Blob);
    expect(await recording?.text()).toBe("audio");

    // Try again: the same bytes go up again (the host deleted its copy) and
    // the transcript arrives once, with no new recording.
    mocks.request.mockResolvedValue({ type: "transcription", text: "ship it" });
    const again = callbacks();
    retryTranscription(recording as Blob, again);
    await settle();
    expect(mocks.uploads).toHaveLength(2);
    expect(await mocks.uploads[1]?.file.text()).toBe("audio");
    mocks.uploads[1]?.resolve({ id: "blob-second" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith(
      { type: "transcribe_audio", speech_epoch: "start", blob: "blob-second" },
      { timeoutMs: 130_000 },
    );
    expect(again.onPhase).toHaveBeenCalledWith("transcribing");
    expect(again.onText).toHaveBeenCalledTimes(1);
    expect(again.onText).toHaveBeenCalledWith("ship it");
    expect(getUserMedia).toHaveBeenCalledTimes(1);
  });

  it("a retry discarded while it uploads cancels the upload and delivers nothing", async () => {
    const again = callbacks();
    const retry = retryTranscription(new Blob(["audio"], { type: "audio/webm" }), again);
    await settle();
    retry.discard();
    expect(mocks.uploads[0]?.cancelled).toBe(true);
    mocks.uploads[0]?.resolve({ id: "blob-late" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith({ type: "discard_recording", blob: "blob-late" });
    expect(again.onText).not.toHaveBeenCalled();
  });

  it("keeps a speech conflict and the original choice through a retry", async () => {
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    await settle();
    const error = { code: "conflict", message: "Speech changed", hint: "Choose a model" } as const;
    mocks.request.mockRejectedValueOnce(new ReinRequestError(error));
    mocks.uploads[0]?.resolve({ id: "first" });
    await settle();
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure).toMatchObject({
      message: error.message,
      hint: error.hint,
      conflict: true,
      recording: expect.any(Blob),
    });
    mocks.speech.speech_epoch = "after";
    retryTranscription(failure.recording, callbacks());
    await settle();
    mocks.uploads[1]?.resolve({ id: "second" });
    await settle();
    expect(mocks.request).toHaveBeenLastCalledWith(
      { type: "transcribe_audio", speech_epoch: "start", blob: "second" },
      expect.anything(),
    );
  });

  it("keeps the recording only for a failure a retry may fix", async () => {
    const failWith = async (error: unknown) => {
      mocks.request.mockReset();
      mocks.request.mockRejectedValueOnce(error);
      mocks.uploads.length = 0;
      const out = callbacks();
      retryTranscription(new Blob(["audio"], { type: "audio/webm" }), out);
      await settle();
      mocks.uploads[0]?.resolve({ id: "blob" });
      await settle();
      const failure = out.onFailure.mock.calls[0]?.[0];
      return failure?.kind === "host" ? failure.recording : "not a host failure";
    };
    const daemon = (
      code: "internal" | "unauthorized" | "not_found" | "rate_limited" | "conflict",
    ) => new ReinRequestError({ code, message: "it failed", hint: null });
    // A provider or server error, a rate limit: kept.
    expect(await failWith(daemon("conflict"))).toBeInstanceOf(Blob);
    expect(await failWith(daemon("internal"))).toBeInstanceOf(Blob);
    expect(await failWith(daemon("rate_limited"))).toBeInstanceOf(Blob);
    // A timeout or a dropped connection: kept.
    expect(
      await failWith(new ReinRequestError(clientProto("internal", "requestTimeout"))),
    ).toBeInstanceOf(Blob);
    // A transport expiry on daemon restart can recover before suspension.
    expect(
      await failWith(new ReinRequestError(clientProto("internal", "sessionExpired"))),
    ).toBeInstanceOf(Blob);
    // A rejected key or missing settings fail the same way again: not kept.
    expect(await failWith(daemon("unauthorized"))).toBeNull();
    expect(await failWith(daemon("not_found"))).toBeNull();
    expect(
      await failWith(new ReinRequestError(clientProto("unauthorized", "sessionExpired"))),
    ).toBeNull();
  });

  it("names which failures may pass", () => {
    const daemon = (code: Parameters<typeof clientProto>[0]) => ({
      code,
      message: "x",
      hint: null,
    });
    expect(transientTranscribeError(daemon("internal"))).toBe(true);
    expect(transientTranscribeError(daemon("origin_unavailable"))).toBe(true);
    expect(transientTranscribeError(daemon("invalid_request"))).toBe(false);
    expect(transientTranscribeError(daemon("unsupported"))).toBe(false);
    expect(transientTranscribeError(daemon("forbidden"))).toBe(false);
    expect(transientTranscribeError(clientProto("internal", "socketClosed"))).toBe(true);
    expect(transientTranscribeError(clientProto("internal", "notConnected"))).toBe(true);
    expect(transientTranscribeError(clientProto("internal", "relaySignedOut"))).toBe(false);
  });

  it("refuses a recording larger than the host transcribes before uploading it", async () => {
    const out = callbacks();
    const tooLarge = new Blob([new Uint8Array(MAX_DICTATION_BYTES + 1)], { type: "audio/webm" });
    retryTranscription(tooLarge, out);
    await settle();
    expect(mocks.uploads).toHaveLength(0);
    expect(out.onFailure).toHaveBeenCalledWith({ kind: "tooLarge" });
  });

  describe("with a speech model on the host", () => {
    beforeEach(() => {
      resetLocalSpeechForTests({
        view: {
          supported: true,
          models: [],
          selected: "whisper-tiny",
          language: null,
          download: null,
          failure: null,
        },
      });
    });

    it("requires local transcription through a settings change and retry", async () => {
      mocks.toSpeechWav.mockResolvedValue(new Blob(["wav"], { type: "audio/wav" }));
      mocks.request.mockRejectedValueOnce(new Error("lost connection"));
      const out = callbacks();
      const session = startDictation("host", "en", out);
      await settle();
      resetLocalSpeechForTests();
      session.finish();
      await settle();
      mocks.uploads[0]?.resolve({ id: "first" });
      await settle();
      const failure = out.onFailure.mock.calls[0]?.[0];
      expect(failure?.kind).toBe("host");
      const recording = failure.recording;
      expect(recording).toBeInstanceOf(Blob);
      retryTranscription(recording, callbacks());
      await settle();
      expect(mocks.toSpeechWav.mock.calls[0]?.[0]).toBe(recording);
      expect(mocks.toSpeechWav.mock.calls[1]?.[0]).toBe(recording);
      mocks.uploads[1]?.resolve({ id: "second" });
      await settle();
      for (const blob of ["first", "second"]) {
        expect(mocks.request).toHaveBeenCalledWith(
          { type: "transcribe_audio", blob, local_only: true, speech_epoch: "start" },
          expect.anything(),
        );
      }
    });

    it("refuses an older host before opening the microphone", async () => {
      mocks.keepsSpeechLocal = false;
      mocks.request.mockResolvedValueOnce({ settings: { generator_id: "one" } });
      mocks.request.mockResolvedValueOnce({ generators: [] });
      const out = callbacks();
      startDictation("host", "en", out);
      await settle();
      await settle();
      expect(out.onFailure).toHaveBeenCalledOnce();
      expect(getUserMedia).not.toHaveBeenCalled();
    });

    it("does not upload local audio to an older host", async () => {
      mocks.keepsSpeechLocal = false;
      const out = callbacks();
      retryTranscription(new Blob(["audio"]), out);
      await settle();
      expect(mocks.uploads).toHaveLength(0);
      expect(out.onFailure).toHaveBeenCalledOnce();
    });

    it("uploads the WAV made from the recording", async () => {
      mocks.toSpeechWav.mockResolvedValue(new Blob(["wav"], { type: "audio/wav" }));
      const recording = new Blob(["audio"], { type: "audio/webm" });
      retryTranscription(recording, callbacks());
      await settle();
      expect(mocks.toSpeechWav).toHaveBeenCalledWith(recording);
      expect(mocks.uploads).toHaveLength(1);
      expect(mocks.uploads[0]?.file.name).toBe("dictation.wav");
      expect(await mocks.uploads[0]?.file.text()).toBe("wav");
    });

    it("refuses a small recording whose WAV is larger than the host transcribes", async () => {
      mocks.toSpeechWav.mockResolvedValue({
        size: MAX_DICTATION_BYTES + 1,
        type: "audio/wav",
      } as Blob);
      const out = callbacks();
      retryTranscription(new Blob(["audio"], { type: "audio/webm" }), out);
      await settle();
      expect(mocks.toSpeechWav).toHaveBeenCalledTimes(1);
      expect(mocks.uploads).toHaveLength(0);
      expect(mocks.request).not.toHaveBeenCalled();
      expect(out.onFailure).toHaveBeenCalledTimes(1);
      expect(out.onFailure).toHaveBeenCalledWith({ kind: "tooLarge" });
    });
  });

  it("keeps a finished recording when the connection drops while it uploads", async () => {
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    await settle();
    expect(mocks.uploads).toHaveLength(1);

    // The connection drops while a chunk waits for its acknowledgement.
    session.suspend();
    expect(mocks.uploads[0]?.cancelled).toBe(true);
    expect(out.onFailure).toHaveBeenCalledTimes(1);
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind).toBe("disconnected");
    const recording = failure?.kind === "disconnected" ? failure.recording : null;
    expect(await recording?.text()).toBe("audio");

    // An upload that finishes anyway is deleted, and nothing is inserted.
    mocks.uploads[0]?.resolve({ id: "blob-late" });
    await settle();
    expect(mocks.request).toHaveBeenCalledWith({ type: "discard_recording", blob: "blob-late" });
    expect(out.onText).not.toHaveBeenCalled();
  });

  it.each([
    ["nothing", [], "audio"],
    ["earlier words", ["first "], "first audio"],
  ])("keeps the last words of a recorder that fails after %s", async (_what, before, text) => {
    const out = callbacks();
    startDictation("host", "en", out);
    await settle();
    const recorder = FakeRecorder.last;
    for (const words of before) recorder?.ondataavailable?.({ data: new Blob([words]) });
    // The error comes first, then the last data and the stop.
    recorder?.onerror?.();
    await settle();
    expect(out.onFailure).toHaveBeenCalledTimes(1);
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind).toBe("interrupted");
    expect(failure?.kind === "interrupted" ? await failure.recording?.text() : null).toBe(text);
    // Offered to try again, never sent by itself.
    expect(out.onText).not.toHaveBeenCalled();
    expect(mocks.uploads).toHaveLength(0);
    expect(tracks[0]?.stopped).toBe(true);
    expect(recorder?.state).toBe("inactive");
  });

  it("does not wait forever for a recorder that fails and never stops", async () => {
    vi.useFakeTimers();
    try {
      const out = callbacks();
      const session = startDictation("host", "en", out);
      await settle();
      const recorder = FakeRecorder.last;
      if (recorder) recorder.stop = () => undefined;
      recorder?.onerror?.();
      recorder?.onerror?.();
      session.finish();
      await settle();
      expect(out.onFailure).not.toHaveBeenCalled();
      vi.advanceTimersByTime(FINAL_DATA_MS);
      expect(out.onFailure).toHaveBeenCalledTimes(1);
      // It failed before it recorded anything.
      expect(out.onFailure).toHaveBeenCalledWith({ kind: "interrupted", recording: null });
      expect(tracks[0]?.stopped).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("fails with a message, releasing the microphone, when the recorder refuses to start", async () => {
    const start = FakeRecorder.prototype.start;
    FakeRecorder.prototype.start = () => {
      throw new Error("NotSupportedError");
    };
    try {
      const out = callbacks();
      const session = startDictation("host", "en", out);
      await settle();
      expect(out.onFailure).toHaveBeenCalledWith({ kind: "service" });
      expect(tracks[0]?.stopped).toBe(true);
      // A stop afterwards has nothing to transcribe and sends nothing.
      session.finish();
      await settle();
      expect(out.onText).not.toHaveBeenCalled();
      expect(mocks.request).not.toHaveBeenCalled();
    } finally {
      FakeRecorder.prototype.start = start;
    }
  });

  it("keeps what was recorded when the recorder stops by itself", async () => {
    const out = callbacks();
    startDictation("host", "en", out);
    await settle();
    // The microphone went away: the recorder stops without being asked.
    FakeRecorder.last?.stop();
    await settle();
    const failure = out.onFailure.mock.calls[0]?.[0];
    expect(failure?.kind).toBe("interrupted");
    // Never sent as if the person had finished, and never lost.
    expect(failure?.kind === "interrupted" ? await failure.recording?.text() : null).toBe("audio");
    expect(mocks.uploads).toHaveLength(0);
    expect(tracks[0]?.stopped).toBe(true);
  });

  it("says there is no microphone instead of blaming permission", async () => {
    getUserMedia.mockRejectedValueOnce(new DOMException("none", "NotFoundError"));
    const out = callbacks();
    startDictation("host", "en", out);
    await settle();
    expect(out.onFailure).toHaveBeenCalledWith({ kind: "noMicrophone" });

    expect(microphoneFailure(new DOMException("no", "NotAllowedError"))).toEqual({
      kind: "permission",
    });
  });

  it("finishes empty when stopped before the microphone opened", async () => {
    let open: (stream: unknown) => void = () => undefined;
    getUserMedia.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          open = resolve;
        }),
    );
    const out = callbacks();
    const session = startDictation("host", "en", out);
    await settle();
    session.finish();
    open({ getTracks: () => tracks });
    await settle();
    expect(out.onText).toHaveBeenCalledWith("");
    expect(tracks[0]?.stopped).toBe(true);
  });
});

describe("the browser's speech engine", () => {
  type Recognition = {
    onaudiostart: (() => void) | null;
    onresult: ((event: unknown) => void) | null;
    onerror: ((event: { error: string }) => void) | null;
    onend: (() => void) | null;
  };
  let last: Recognition | null = null;

  beforeEach(() => {
    class FakeRecognition {
      onresult = null;
      onerror = null;
      onend = null;
      constructor() {
        last = this as unknown as Recognition;
      }
      start() {}
      stop() {}
      abort() {}
    }
    (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition =
      FakeRecognition;
  });

  afterEach(() => {
    delete (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition;
  });

  it("announces listening only once the browser starts taking audio", () => {
    const out = callbacks();
    startDictation("browser", "en", out);
    expect(out.onPhase).not.toHaveBeenCalled();
    last?.onaudiostart?.();
    expect(out.onPhase).toHaveBeenCalledExactlyOnceWith("listening");
    last?.onend?.();
  });

  it("reports a missing microphone, not an empty transcript", () => {
    const out = callbacks();
    startDictation("browser", "en", out);
    last?.onerror?.({ error: "audio-capture" });
    last?.onend?.();
    expect(out.onFailure).toHaveBeenCalledWith({ kind: "noMicrophone" });
    expect(out.onText).not.toHaveBeenCalled();
  });

  it.each(["audio-capture", "network", "not-allowed"])(
    "delivers the words that came before it fails with %s",
    (error) => {
      const out = { ...callbacks(), onCut: vi.fn() };
      startDictation("browser", "en", out);
      const heard = (transcript: string, isFinal: boolean) =>
        Object.assign([{ transcript }], { isFinal });
      last?.onresult?.({ resultIndex: 0, results: [heard("ship", true), heard("it", false)] });
      last?.onerror?.({ error });
      last?.onend?.();
      expect(out.onCut).toHaveBeenCalledExactlyOnceWith("interrupted");
      expect(out.onText).toHaveBeenCalledExactlyOnceWith("ship it");
      expect(out.onFailure).not.toHaveBeenCalled();
    },
  );
});
