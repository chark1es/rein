// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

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
      <DictationButton target={ref} onChange={setText} disabled={false} active />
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

  it("is hidden when nothing here can transcribe, and the shortcut points to Settings", () => {
    setDictationPreference("host");
    render(<Composer />);
    expect(screen.queryByRole("button", { name: "Dictate" })).toBeNull();
    act(() => {
      window.dispatchEvent(new CustomEvent(DICTATE_EVENT));
    });
    expect(mocks.toast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Dictation isn't set up on this device" }),
    );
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
