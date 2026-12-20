// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import type { DictationCallbacks } from "./session";

const mocks = vi.hoisted(() => ({
  toast: vi.fn(),
  app: { connection: { status: "offline" } },
  started: [] as DictationCallbacks[],
  retried: [] as Array<{ recording: Blob; callbacks: DictationCallbacks }>,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
  navigate: vi.fn(),
  pushToast: mocks.toast,
}));

vi.mock("./session", () => ({
  startDictation: (_engine: unknown, _language: string, callbacks: DictationCallbacks) => {
    mocks.started.push(callbacks);
    return { finish: vi.fn(), discard: vi.fn() };
  },
  retryTranscription: (recording: Blob, callbacks: DictationCallbacks) => {
    mocks.retried.push({ recording, callbacks });
    return { finish: vi.fn(), discard: vi.fn() };
  },
}));

import { DictationButton } from "./DictationButton";
import {
  dropFailedRecording,
  failedRecordingScope,
  resetHostDictationForTests,
} from "./dictationStore";
import { resetDictationPreferenceForTests } from "./engine";

await ensureNamespaces(["composer"]);

/** One box whose draft follows the open thread, like the real composer. */
function ThreadComposer({ thread }: { thread: "a" | "b" }) {
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const [drafts, setDrafts] = useState({ a: "", b: "" });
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

/** The action of the last toast. */
function lastToastAction(): { label: string; onClick: () => void } {
  const input = mocks.toast.mock.calls.at(-1)?.[0] as {
    action: { label: string; onClick: () => void };
  };
  return input.action;
}

const hostFailure = (recording: Blob) => ({
  kind: "host" as const,
  message: "the relay connection dropped",
  hint: null,
  recording,
});

beforeEach(() => {
  resetDictationPreferenceForTests();
  resetHostDictationForTests();
  dropFailedRecording();
  // Any engine will do: the session module is a stand-in.
  (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition = class {};
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
    callback(0);
    return 0;
  });
  mocks.started.length = 0;
  mocks.retried.length = 0;
});

afterEach(() => {
  cleanup();
  delete (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition;
  vi.restoreAllMocks();
  mocks.toast.mockReset();
});

describe("a dictation the host failed to transcribe", () => {
  it("offers Try again, which sends the same recording and inserts its text", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recording = new Blob(["audio"]);
    act(() => mocks.started[0]?.onFailure(hostFailure(recording)));

    const action = lastToastAction();
    expect(action.label).toBe("Try again");
    act(() => action.onClick());
    expect(mocks.retried).toHaveLength(1);
    expect(mocks.retried[0]?.recording).toBe(recording);
    expect(mocks.started).toHaveLength(1);

    act(() => mocks.retried[0]?.callbacks.onText("ship it"));
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("ship it");
    // Used once: pressing Try again again sends nothing.
    act(() => action.onClick());
    expect(mocks.retried).toHaveLength(1);
  });

  it("keeps it across another failure, and points at settings when nothing was kept", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recording = new Blob(["audio"]);
    act(() => mocks.started[0]?.onFailure(hostFailure(recording)));
    act(() => lastToastAction().onClick());
    act(() => mocks.retried[0]?.callbacks.onFailure(hostFailure(recording)));
    expect(lastToastAction().label).toBe("Try again");
    expect(failedRecordingScope()).toBe("host/a");

    // A failure with nothing to send again (too large) points at settings.
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    expect(failedRecordingScope()).toBeNull();
    act(() =>
      mocks.started[1]?.onFailure({
        kind: "host",
        message: "too big",
        hint: null,
        recording: null,
      }),
    );
    expect(lastToastAction().label).toBe("Voice settings");
  });

  it("is dropped when the person moves to another thread", () => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure(hostFailure(new Blob(["audio"]))));
    const action = lastToastAction();

    view.rerender(<ThreadComposer thread="b" />);
    expect(failedRecordingScope()).toBeNull();
    act(() => action.onClick());
    expect(mocks.retried).toHaveLength(0);
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("");
  });
});
