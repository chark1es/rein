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

vi.mock("@/lib/store/appStore", () => {
  const client = { request: mocks.request, keepsSpeechLocal: true };
  return {
    getClient: () => client,
    useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
    navigate: vi.fn(),
    pushToast: mocks.toast,
  };
});

import { DICTATE_EVENT, DictationButton } from "./DictationButton";
import { resetHostDictationForTests } from "./dictationStore";
import { resetDictationPreferenceForTests, setDictationPreference } from "./engine";

await ensureNamespaces(["composer", "thread"]);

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
  mocks.request.mockReset();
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
      let answer = () => {};
      mocks.request.mockReturnValueOnce(
        new Promise((resolve) => {
          answer = () => resolve({ view: { speech_epoch: "start" } });
        }),
      );
      const view = render(<ThreadComposer thread="a" />);
      const button = screen.getByRole("button", { name: "Dictate" });
      fireEvent.pointerEnter(button);
      fireEvent.focus(button);
      expect(mocks.request).toHaveBeenCalledTimes(1);
      expect(getUserMedia).not.toHaveBeenCalled();
      fireEvent.click(button);
      expect(screen.getByText("Starting").closest(".q-swap")).toBeTruthy();
      expect(screen.queryByText("Listening")).toBeNull();
      expect(getUserMedia).not.toHaveBeenCalled();
      await act(async () => answer());
      expect(mocks.request).toHaveBeenCalledTimes(1);
      expect(getUserMedia).toHaveBeenCalledOnce();
      expect(screen.getByText("Listening").closest(".q-swap")).toBeTruthy();
      expect(screen.queryByText("Starting")).toBeNull();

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

const elsewhere = vi.fn();
/** One box that holds the draft, or a queued message opened over it. */
function QueueComposer({ message, dialog = false }: { message: string | null; dialog?: boolean }) {
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const [texts, setTexts] = useState<Record<string, string>>({ draft: "my draft", qm: "queued" });
  const shown = message ?? "draft";
  return (
    <>
      <textarea aria-label="draft" ref={ref} value={texts[shown]} readOnly />
      <input aria-label="other field" />
      <DictationButton
        scope="host/a"
        draft={message}
        onElsewhere={elsewhere}
        target={ref}
        onChange={(value) => setTexts((current) => ({ ...current, [shown]: value }))}
        disabled={false}
        active
      />
      {dialog ? <div role="dialog" aria-modal="true" /> : null}
    </>
  );
}

describe("dictation and what the person does meanwhile", () => {
  const box = () => screen.getByLabelText<HTMLTextAreaElement>("draft");
  const start = () => fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
  const stop = () => fireEvent.click(screen.getByRole("button", { name: "Stop and transcribe" }));

  /** Animation frames that wait, as a browser's do, for what was rendered. */
  const holdFrames = () => {
    const waiting: FrameRequestCallback[] = [];
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) =>
      waiting.push(callback),
    );
    const run = () =>
      act(() => {
        for (const callback of waiting.splice(0)) callback(0);
      });
    return { run };
  };

  afterEach(() => elsewhere.mockReset());

  it.each([
    ["opens", null, "qm"],
    ["closes", "qm", null],
  ])("never puts words into another message when a queued one %s", (_, from, to) => {
    const view = render(<QueueComposer message={from} />);
    start();
    act(() => FakeRecognition.last?.say("spoken words"));
    view.rerender(<QueueComposer message={to} />);
    // The recording goes on: the thread is the same.
    expect(FakeRecognition.last?.aborted).toBe(false);
    const before = box().value;
    stop();
    expect(box().value).toBe(before);
    expect(elsewhere).toHaveBeenCalledExactlyOnceWith("spoken words");
  });

  it("leaves Escape to a dialog over the box and to an input method", () => {
    const view = render(<QueueComposer message={null} dialog />);
    start();
    expect(fireEvent.keyDown(window, { key: "Escape" })).toBe(true);
    view.rerender(<QueueComposer message={null} />);
    expect(fireEvent.keyDown(window, { key: "Escape", keyCode: 229 })).toBe(true);
    expect(FakeRecognition.last?.aborted).toBe(false);
    expect(fireEvent.keyDown(window, { key: "Escape" })).toBe(false);
    expect(FakeRecognition.last?.aborted).toBe(true);
  });

  it("never takes the focus from the field the person went on to", () => {
    render(<QueueComposer message={null} />);
    start();
    act(() => FakeRecognition.last?.say("spoken words"));
    const frames = holdFrames();
    const other = screen.getByLabelText("other field");
    other.focus();
    stop();
    frames.run();
    expect(box().value).toBe("my draft spoken words");
    expect(document.activeElement).toBe(other);
  });

  it("puts the words where the person left the caret, and at the end if they never were there", () => {
    const say = () => {
      start();
      act(() => FakeRecognition.last?.say("spoken words"));
      stop();
    };
    render(<QueueComposer message={null} />);
    say();
    expect(box().value).toBe("my draft spoken words");
    cleanup();

    render(<QueueComposer message={null} />);
    box().focus();
    box().setSelectionRange(2, 2);
    // On to the mic, as a click does.
    screen.getByRole("button", { name: "Dictate" }).focus();
    say();
    expect(box().value).toBe("my spoken words draft");
    cleanup();

    // The very start is a place too, for somebody who went there.
    render(<QueueComposer message={null} />);
    box().focus();
    box().setSelectionRange(0, 0);
    screen.getByRole("button", { name: "Dictate" }).focus();
    say();
    expect(box().value).toBe("spoken words my draft");
  });

  it("puts the caret after the words when the focus is nowhere else", () => {
    render(<QueueComposer message={null} />);
    start();
    act(() => FakeRecognition.last?.say("spoken words"));
    const frames = holdFrames();
    stop();
    frames.run();
    expect(document.activeElement).toBe(box());
    expect(box().selectionStart).toBe("my draft spoken words".length);
  });
});
