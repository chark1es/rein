// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { StrictMode, useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import type { DictationCallbacks } from "./session";

const mocks = vi.hoisted(() => {
  const count = { toasts: 0 };
  return {
    count,
    toast: vi.fn((_input: unknown) => `toast-${++count.toasts}`),
    dismissed: [] as unknown[],
    app: { connection: { status: "offline" } },
    started: [] as DictationCallbacks[],
    sessions: [] as Array<{ discard: ReturnType<typeof vi.fn>; suspend: ReturnType<typeof vi.fn> }>,
    refuseRetry: false,
    retried: [] as Array<{ recording: Blob; callbacks: DictationCallbacks }>,
  };
});

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
  navigate: vi.fn(),
  pushToast: mocks.toast,
  dismissToast: (id: unknown) => mocks.dismissed.push(id),
}));

vi.mock("./session", () => ({
  startDictation: (_engine: unknown, _language: string, callbacks: DictationCallbacks) => {
    mocks.started.push(callbacks);
    const session = { finish: vi.fn(), discard: vi.fn(), suspend: vi.fn() };
    mocks.sessions.push(session);
    return session;
  },
  retryTranscription: (recording: Blob, callbacks: DictationCallbacks) => {
    mocks.retried.push({ recording, callbacks });
    if (mocks.refuseRetry) {
      callbacks.onFailure({
        kind: "host",
        message: "Update the host",
        hint: null,
        recording: null,
      });
    }
    return { finish: vi.fn(), discard: vi.fn(), suspend: vi.fn() };
  },
}));

import { DictationButton } from "./DictationButton";
import {
  dropFailedRecording,
  failedRecordingScope,
  resetHostDictationForTests,
} from "./dictationStore";
import { resetDictationPreferenceForTests } from "./engine";

await ensureNamespaces(["composer", "thread"]);

/** One box whose draft follows the open thread, like the real composer. */
function ThreadComposer({ thread, disabled = false }: { thread: "a" | "b"; disabled?: boolean }) {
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
        disabled={disabled}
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
  mocks.sessions.length = 0;
  mocks.retried.length = 0;
  mocks.refuseRetry = false;
  mocks.dismissed.length = 0;
  mocks.count.toasts = 0;
});

afterEach(() => {
  cleanup();
  delete (window as unknown as { webkitSpeechRecognition?: unknown }).webkitSpeechRecognition;
  vi.restoreAllMocks();
  mocks.toast.mockClear();
});

describe("a dictation the host failed to transcribe", () => {
  it("can record again when the retry fails before it returns", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure(hostFailure(new Blob(["audio"]))));
    mocks.refuseRetry = true;
    act(() => lastToastAction().onClick());
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    expect(mocks.started).toHaveLength(2);
  });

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

    // The mic sends it again; a failure with nothing worth sending again (a
    // rejected key) points at settings and keeps nothing.
    fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    expect(failedRecordingScope()).toBeNull();
    expect(mocks.retried).toHaveLength(2);
    act(() =>
      mocks.retried[1]?.callbacks.onFailure({
        kind: "host",
        message: "the key was rejected",
        hint: null,
        recording: null,
      }),
    );
    expect(lastToastAction().label).toBe("Voice settings");
    expect(failedRecordingScope()).toBeNull();
  });

  it.each(["a", "b"] as const)("returns from Voice settings to draft %s", (thread) => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recording = new Blob(["audio"]);
    act(() =>
      mocks.started[0]?.onFailure({
        ...hostFailure(recording),
        message: "The speech setting changed.",
        conflict: true,
      }),
    );
    const action = lastToastAction();
    expect(action.label).toBe("Voice settings");
    act(() => action.onClick());
    view.unmount();
    expect(failedRecordingScope()).toBe("host/a");
    render(
      <StrictMode>
        <ThreadComposer thread={thread} />
      </StrictMode>,
    );
    if (thread === "a") {
      fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
      expect(mocks.retried[0]?.recording).toBe(recording);
    } else {
      expect(failedRecordingScope()).toBeNull();
      expect(mocks.retried).toHaveLength(0);
    }
  });

  it("discards an expired choice and starts a new recording after returning from settings", () => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const failure = { ...hostFailure(new Blob(["audio"])), conflict: true };
    act(() => mocks.started[0]?.onFailure(failure));
    act(() => lastToastAction().onClick());
    view.unmount();
    render(<ThreadComposer thread="a" />);
    const discard = { name: "Discard and record again" };
    expect(screen.getByRole("button", discard)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    act(() => mocks.retried[0]?.callbacks.onFailure(failure));
    fireEvent.click(screen.getByRole("button", discard));
    expect(failedRecordingScope()).toBeNull();
    expect(mocks.retried).toHaveLength(1);
    expect(mocks.started).toHaveLength(2);
    expect(screen.queryByRole("button", discard)).toBeNull();
    expect(mocks.dismissed).toContain("toast-2");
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

  it("sends the kept recording again from the mic after the toast has gone", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recording = new Blob(["audio"]);
    act(() => mocks.started[0]?.onFailure(hostFailure(recording)));
    // The toast closed on its own after eight seconds; the mic says what it does now.
    const mic = screen.getByRole("button", { name: "Send the recording again" });
    fireEvent.click(mic);
    expect(mocks.retried).toHaveLength(1);
    expect(mocks.retried[0]?.recording).toBe(recording);
    expect(mocks.started).toHaveLength(1);
    act(() => mocks.retried[0]?.callbacks.onText("ship it"));
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("ship it");
    // Used: the next press records again.
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    expect(mocks.started).toHaveLength(2);
  });

  it("binds Try again to its own recording", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure(hostFailure(new Blob(["one"]))));
    const first = lastToastAction();
    // The mic sends it again, and that fails too: a newer recording is kept.
    fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    const newer = new Blob(["two"]);
    act(() => mocks.retried[0]?.callbacks.onFailure(hostFailure(newer)));
    const second = lastToastAction();
    expect(mocks.dismissed).toContain("toast-1");

    act(() => first.onClick());
    expect(mocks.retried).toHaveLength(1);
    act(() => second.onClick());
    expect(mocks.retried).toHaveLength(2);
    expect(mocks.retried[1]?.recording).toBe(newer);
  });

  it("is dropped, with its toast, when the composer closes", () => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure(hostFailure(new Blob(["audio"]))));
    expect(failedRecordingScope()).toBe("host/a");
    view.unmount();
    expect(failedRecordingScope()).toBeNull();
    expect(mocks.dismissed).toEqual(["toast-1"]);
  });

  it("keeps a finished recording when the connection drops, and goes on with one being made", () => {
    const view = render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onPhase("transcribing"));
    view.rerender(<ThreadComposer thread="a" disabled />);
    expect(mocks.sessions[0]?.suspend).toHaveBeenCalledTimes(1);
    expect(mocks.sessions[0]?.discard).not.toHaveBeenCalled();
    const recording = new Blob(["audio"]);
    act(() => mocks.started[0]?.onFailure({ kind: "disconnected", recording }));
    expect(lastToastAction().label).toBe("Try again");
    expect(failedRecordingScope()).toBe("host/a");

    // Back online: the mic sends it again.
    view.rerender(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    expect(mocks.retried[0]?.recording).toBe(recording);

    // Still recording when it drops: it goes on, and Stop is what needs the host.
    act(() => mocks.retried[0]?.callbacks.onText(""));
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[1]?.onPhase("listening"));
    view.rerender(<ThreadComposer thread="a" disabled />);
    expect(mocks.sessions[1]?.discard).not.toHaveBeenCalled();
    expect(mocks.sessions[1]?.suspend).not.toHaveBeenCalled();
    // Back before Stop: transcribed as if nothing had happened.
    view.rerender(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Stop and transcribe" }));
    act(() => mocks.started[1]?.onPhase("transcribing"));
    expect(mocks.sessions[1]?.suspend).not.toHaveBeenCalled();
    act(() => mocks.started[1]?.onText("ship it"));
    expect(screen.getByLabelText<HTMLTextAreaElement>("draft").value).toBe("ship it");

    // Stopped while the host is still away: kept.
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[2]?.onPhase("listening"));
    view.rerender(<ThreadComposer thread="a" disabled />);
    fireEvent.click(screen.getByRole("button", { name: "Stop and transcribe" }));
    act(() => mocks.started[2]?.onPhase("transcribing"));
    expect(mocks.sessions[2]?.suspend).toHaveBeenCalledTimes(1);
  });

  it("says when nothing was heard, and nothing for one that was discarded", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onText("  "));
    expect(mocks.toast).toHaveBeenCalledTimes(1);
    expect(mocks.toast.mock.calls[0]?.[0]).toMatchObject({ title: "Nothing was heard" });

    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(mocks.sessions[1]?.discard).toHaveBeenCalledTimes(1);
    expect(mocks.toast).toHaveBeenCalledTimes(1);
  });

  it("keeps the screen on while it listens, and lets go however it ends", async () => {
    const released = vi.fn(async () => undefined);
    const request = vi.fn(async () => ({ release: released }));
    Object.defineProperty(navigator, "wakeLock", { configurable: true, value: { request } });
    try {
      const view = render(<ThreadComposer thread="a" />);
      const start = async (index: number) => {
        fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
        await act(async () => mocks.started[index]?.onPhase("listening"));
      };
      await start(0);
      expect(request).toHaveBeenCalledTimes(1);
      expect(released).not.toHaveBeenCalled();
      // The system dropped it while the page was hidden.
      await act(async () => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(request).toHaveBeenCalledTimes(2);
      act(() => mocks.started[0]?.onPhase("transcribing"));
      expect(released).toHaveBeenCalledTimes(1);
      act(() => mocks.started[0]?.onText("done"));

      await start(1);
      fireEvent.keyDown(window, { key: "Escape" });
      expect(released).toHaveBeenCalledTimes(2);

      await start(2);
      act(() => mocks.started[2]?.onFailure({ kind: "muted" }));
      expect(released).toHaveBeenCalledTimes(3);

      await start(3);
      view.unmount();
      expect(released).toHaveBeenCalledTimes(4);
    } finally {
      delete (navigator as { wakeLock?: unknown }).wakeLock;
    }
  });

  it("says why a recording was cut short, and keeps one that stopped by itself", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onCut?.("muted"));
    expect(mocks.toast.mock.calls.at(-1)?.[0]).toMatchObject({
      title: "The microphone was muted",
      description: expect.stringContaining("What you said so far"),
    });
    act(() => mocks.started[0]?.onText("so far"));

    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    const recording = new Blob(["audio"], { type: "audio/webm" });
    act(() => mocks.started[1]?.onFailure({ kind: "interrupted", recording }));
    expect(failedRecordingScope()).toBe("host/a");
    expect(mocks.toast.mock.calls.at(-1)?.[0]).toMatchObject({
      action: { label: "Try again" },
      description: expect.stringContaining("sends what was recorded"),
    });
  });

  it("points at Voice settings, keeping nothing, for a settings or size failure", () => {
    render(<ThreadComposer thread="a" />);
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure({ kind: "tooLarge" }));
    expect(failedRecordingScope()).toBeNull();
    const input = mocks.toast.mock.calls.at(-1)?.[0] as { description?: string; action?: unknown };
    expect(input.description).toContain("25 MB");
    expect(input.action).toBeUndefined();
  });
});

describe("a kept recording and the text it was spoken for", () => {
  it.each(["its Try again", "the mic"])("never goes into another one, sent again by %s", (by) => {
    const elsewhere = vi.fn();
    const changed = vi.fn();
    const box = { current: document.createElement("textarea") };
    const button = (draft: string | null) => (
      <DictationButton
        scope="host/a"
        draft={draft}
        onElsewhere={elsewhere}
        target={box}
        onChange={changed}
        disabled={false}
        active
      />
    );
    const view = render(button(null));
    fireEvent.click(screen.getByRole("button", { name: "Dictate" }));
    act(() => mocks.started[0]?.onFailure(hostFailure(new Blob(["audio"]))));

    // A queued message has the box by now.
    view.rerender(button("qm_one"));
    if (by === "the mic") {
      fireEvent.click(screen.getByRole("button", { name: "Send the recording again" }));
    } else {
      act(() => lastToastAction().onClick());
    }
    act(() => mocks.retried[0]?.callbacks.onText("for the draft"));
    expect(changed).not.toHaveBeenCalled();
    expect(elsewhere).toHaveBeenCalledExactlyOnceWith("for the draft");
  });
});
