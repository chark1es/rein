// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  toast: vi.fn(),
  app: { connection: { status: "offline" } },
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: mocks.request }),
  useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
  navigate: vi.fn(),
  pushToast: mocks.toast,
}));

import { DICTATE_EVENT, DictationButton } from "./DictationButton";
import { resetHostDictationForTests } from "./dictationStore";
import { resetDictationPreferenceForTests, setDictationPreference } from "./engine";

await ensureNamespaces(["composer"]);

type Handler = ((event: never) => void) | null;

/** A stand-in for the browser's SpeechRecognition that the test drives. */
class FakeRecognition {
  static last: FakeRecognition | null = null;
  lang = "";
  continuous = false;
  interimResults = false;
  onresult: Handler = null;
  onerror: Handler = null;
  onend: (() => void) | null = null;
  started = false;
  aborted = false;
  constructor() {
    FakeRecognition.last = this;
  }
  start() {
    this.started = true;
  }
  stop() {
    this.onend?.();
  }
  abort() {
    this.aborted = true;
    this.onend?.();
  }
  say(text: string) {
    this.onresult?.({
      resultIndex: 0,
      results: [{ isFinal: true, 0: { transcript: text } }],
    } as never);
  }
}

function Composer({ initial = "" }: { initial?: string }) {
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const [text, setText] = useState(initial);
  return (
    <>
      <textarea
        aria-label="draft"
        ref={ref}
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      <DictationButton scope="thread-a" target={ref} onChange={setText} disabled={false} active />
    </>
  );
}

/**
 * One box whose draft follows the open thread, like the real composer: the
 * same textarea shows another thread's text after a switch.
 */
function ThreadComposer({ thread }: { thread: "a" | "b" }) {
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const [drafts, setDrafts] = useState({ a: "draft a", b: "draft b" });
  return (
    <>
      <textarea
        aria-label="draft"
        ref={ref}
        value={drafts[thread]}
        onChange={(e) => setDrafts({ ...drafts, [thread]: e.target.value })}
      />
      <DictationButton
        scope={`host/${thread}`}
        target={ref}
        onChange={(value) => setDrafts((current) => ({ ...current, [thread]: value }))}
        disabled={false}
        active
      />
    </>
  );
}

beforeEach(() => {
  resetDictationPreferenceForTests();
  resetHostDictationForTests();
  (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition =
    FakeRecognition;
  FakeRecognition.last = null;
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
    callback(0);
    return 0;
  });
});

afterEach(() => {
  cleanup();
  delete (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition;
  vi.restoreAllMocks();
  mocks.toast.mockReset();
});

describe("dictation in the composer", () => {
  it("puts what was said at the cursor when the person stops", () => {
    render(<Composer initial="fix the" />);
    const draft = screen.getByLabelText<HTMLTextAreaElement>("draft");
    draft.setSelectionRange(7, 7);

    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recognition = FakeRecognition.last;
    expect(recognition?.started).toBe(true);
    expect(recognition?.continuous).toBe(true);

    act(() => recognition?.say("flaky test"));
    fireEvent.click(screen.getByRole("button", { name: "Stop and transcribe" }));

    expect(draft.value).toBe("fix the flaky test");
    expect(draft.selectionStart).toBe(18);
    expect(screen.getByRole("button", { name: "Dictate" })).toBeTruthy();
  });

  it("starts and stops from the shortcut, and Esc throws the recording away", () => {
    render(<Composer initial="keep" />);
    act(() => {
      window.dispatchEvent(new CustomEvent(DICTATE_EVENT));
    });
    const recognition = FakeRecognition.last;
    expect(recognition?.started).toBe(true);
    act(() => recognition?.say("never mind"));

    fireEvent.keyDown(window, { key: "Escape" });
    expect(recognition?.aborted).toBe(true);
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("keep");
  });

  it("says nothing until the host's dictation settings answer", () => {
    // This device can record; only the host's answer is missing.
    (globalThis as { MediaRecorder?: unknown }).MediaRecorder = class {};
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn() },
    });
    try {
      setDictationPreference("host");
      render(<Composer />);
      expect(screen.queryByRole("button", { name: "Dictate" })).toBeNull();
      act(() => {
        window.dispatchEvent(new CustomEvent(DICTATE_EVENT));
      });
      expect(mocks.toast).not.toHaveBeenCalled();
      // Once the host answers that nothing is set up, the shortcut says so.
      act(() => {
        resetHostDictationForTests({ loaded: true, settings: null });
      });
      act(() => {
        window.dispatchEvent(new CustomEvent(DICTATE_EVENT));
      });
      expect(mocks.toast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Dictation isn't set up on this device" }),
      );
    } finally {
      delete (globalThis as { MediaRecorder?: unknown }).MediaRecorder;
      Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: undefined });
    }
  });

  it("is hidden when nothing here can transcribe, and the shortcut points to Settings", () => {
    setDictationPreference("host");
    resetHostDictationForTests({ loaded: true, settings: null });
    render(<Composer />);
    expect(screen.queryByRole("button", { name: "Dictate" })).toBeNull();
    act(() => {
      window.dispatchEvent(new CustomEvent(DICTATE_EVENT));
    });
    expect(mocks.toast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Dictation isn't set up on this device" }),
    );
  });

  it("throws away a recording when the thread changes under it", () => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recognition = FakeRecognition.last;
    act(() => recognition?.say("meant for a"));

    view.rerender(<ThreadComposer thread="b" />);

    expect(recognition?.aborted).toBe(true);
    const draft = screen.getByLabelText<HTMLTextAreaElement>("draft");
    expect(draft.value).toBe("draft b");
    // Back on thread A, nothing was added there either, and the button is idle.
    view.rerender(<ThreadComposer thread="a" />);
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("draft a");
    expect(screen.getByRole("button", { name: "Dictate" })).toBeTruthy();
  });

  it("releases the microphone when the thread changes while the host engine records", async () => {
    const track = { stopped: false, stop: () => (track.stopped = true) };
    const getUserMedia = vi.fn(async () => ({ getTracks: () => [track] }));
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia },
    });
    class Recorder {
      static isTypeSupported = () => true;
      state = "inactive";
      mimeType = "audio/webm";
      ondataavailable: unknown = null;
      onstop: (() => void) | null = null;
      onerror: unknown = null;
      start() {
        this.state = "recording";
      }
      stop() {
        this.state = "inactive";
        this.onstop?.();
      }
    }
    (globalThis as { MediaRecorder?: unknown }).MediaRecorder = Recorder;
    setDictationPreference("host");
    resetHostDictationForTests({
      loaded: true,
      settings: { generator_id: "gen-1", model: "speech", language: null },
    });
    try {
      const view = render(<ThreadComposer thread="a" />);
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
      });
      expect(getUserMedia).toHaveBeenCalled();

      await act(async () => {
        view.rerender(<ThreadComposer thread="b" />);
      });

      expect(track.stopped).toBe(true);
      expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("draft b");
      // Nothing was uploaded or sent for transcription.
      expect(mocks.request).not.toHaveBeenCalledWith(
        expect.objectContaining({ type: "transcribe_audio" }),
        expect.anything(),
      );
      expect(screen.getByRole("button", { name: "Dictate" })).toBeTruthy();
    } finally {
      delete (globalThis as { MediaRecorder?: unknown }).MediaRecorder;
    }
  });

  it("explains a refused microphone instead of failing silently", () => {
    render(<Composer />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => FakeRecognition.last?.onerror?.({ error: "not-allowed" } as never));
    expect(mocks.toast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "error", title: "Couldn't transcribe" }),
    );
  });
});
