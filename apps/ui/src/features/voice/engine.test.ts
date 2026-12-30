// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import {
  canRecord,
  chooseDictationEngine,
  type DictationAbilities,
  speechRecognitionCtor,
} from "./engine";
import { insertTranscript } from "./insert";
import { recordingMimeType } from "./session";

await ensureNamespaces(["composer"]);

const none: DictationAbilities = { browserSpeech: false, recorder: false, hostReady: false };

describe("choosing a dictation engine", () => {
  it("prefers the browser's own engine, then the host, on Automatic", () => {
    expect(
      chooseDictationEngine("auto", { browserSpeech: true, recorder: true, hostReady: true }),
    ).toEqual({ engine: "browser", reason: null });
    expect(
      chooseDictationEngine("auto", { browserSpeech: false, recorder: true, hostReady: true }),
    ).toEqual({ engine: "host", reason: null });
  });

  it("says why nothing is available, so Settings can explain it", () => {
    expect(chooseDictationEngine("auto", { ...none, recorder: true })).toEqual({
      engine: null,
      reason: "hostNotSetUp",
    });
    expect(chooseDictationEngine("auto", none)).toEqual({ engine: null, reason: "nothing" });
    expect(
      chooseDictationEngine("off", { browserSpeech: true, recorder: true, hostReady: true }),
    ).toEqual({ engine: null, reason: "off" });
  });

  it("never swaps a picked engine for the other one", () => {
    expect(
      chooseDictationEngine("browser", { browserSpeech: false, recorder: true, hostReady: true }),
    ).toEqual({ engine: null, reason: "browserUnsupported" });
    expect(
      chooseDictationEngine("host", { browserSpeech: true, recorder: true, hostReady: false }),
    ).toEqual({ engine: null, reason: "hostNotSetUp" });
    expect(
      chooseDictationEngine("host", { browserSpeech: true, recorder: false, hostReady: true }),
    ).toEqual({ engine: null, reason: "recorderUnsupported" });
  });
});

describe("detecting what the page can do", () => {
  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("uses the browser's speech recognition, prefixed or not", () => {
    class Recognition {}
    expect(speechRecognitionCtor({ webkitSpeechRecognition: Recognition } as never)).toBe(
      Recognition,
    );
    expect(speechRecognitionCtor({ SpeechRecognition: Recognition } as never)).toBe(Recognition);
    expect(speechRecognitionCtor({} as never)).toBeNull();
  });

  it("does not count a Tauri webview's speech API, which has no service behind it", () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
      invoke: () => Promise.resolve(),
      transformCallback: () => 1,
    };
    class Recognition {}
    expect(speechRecognitionCtor({ webkitSpeechRecognition: Recognition } as never)).toBeNull();
  });

  it("needs both a microphone API and a recorder to record for the host", () => {
    const mediaDevices = { getUserMedia: () => Promise.resolve() };
    class MediaRecorder {}
    expect(canRecord({ navigator: { mediaDevices }, MediaRecorder } as never)).toBe(true);
    expect(canRecord({ navigator: { mediaDevices } } as never)).toBe(false);
    expect(canRecord({ navigator: {}, MediaRecorder } as never)).toBe(false);
  });

  it("records in a format transcription endpoints read, WebM first", () => {
    expect(recordingMimeType(() => true)).toBe("audio/webm;codecs=opus");
    // Safari records MP4.
    expect(recordingMimeType((type) => type === "audio/mp4")).toBe("audio/mp4");
    expect(recordingMimeType(() => false)).toBeNull();
  });
});

describe("putting a transcript in the draft", () => {
  it("inserts at the cursor with a space on each side where needed", () => {
    expect(insertTranscript("fix the", 7, 7, "flaky test")).toEqual({
      value: "fix the flaky test",
      caret: 18,
    });
    expect(insertTranscript("fix test", 4, 4, "the flaky")).toEqual({
      value: "fix the flaky test",
      caret: 13,
    });
    expect(insertTranscript("", 0, 0, "  hello ")).toEqual({ value: "hello", caret: 5 });
  });

  it("replaces a selection and leaves the draft alone for an empty transcript", () => {
    expect(insertTranscript("fix XXX now", 4, 7, "it")).toEqual({
      value: "fix it now",
      caret: 6,
    });
    expect(insertTranscript("keep me", 2, 2, "   ")).toEqual({ value: "keep me", caret: 2 });
  });

  it("leaves no gap in Japanese or Chinese, nor before a mark that is there", () => {
    expect(insertTranscript("今日は晴れ", 3, 3, "とても").value).toBe("今日はとても晴れ");
    expect(insertTranscript("打开", 2, 2, "GitHub").value).toBe("打开GitHub");
    expect(insertTranscript("first, last", 5, 5, "of all").value).toBe("first of all, last");
    expect(insertTranscript("call (now)", 6, 6, "me").value).toBe("call (me now)");
  });

  it("still separates Korean words", () => {
    expect(insertTranscript("오늘은", 3, 3, "맑아요").value).toBe("오늘은 맑아요");
  });

  it("appends when the box has no cursor yet", () => {
    expect(insertTranscript("hello", null, null, "world")).toEqual({
      value: "hello world",
      caret: 11,
    });
  });
});
