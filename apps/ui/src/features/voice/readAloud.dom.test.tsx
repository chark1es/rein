// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  toast: vi.fn(),
  listeners: new Set<() => void>(),
  ui: { route: { kind: "thread", threadId: "a" }, selectedThreadId: "a" },
}));

vi.mock("@/lib/toast", () => ({ pushToast: mocks.toast }));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ ui: mocks.ui }),
  store: {
    subscribe: (listener: () => void) => {
      mocks.listeners.add(listener);
      return () => mocks.listeners.delete(listener);
    },
  },
}));

import { ensureNamespaces } from "@/lib/i18n";
import { ReadAloudButton } from "./ReadAloudButton";
import { chooseVoice, resetReadAloudForTests, setReadAloudPrefs } from "./readAloud";

await ensureNamespaces(["thread"]);

class FakeUtterance {
  lang = "";
  rate = 1;
  voice: SpeechSynthesisVoice | null = null;
  onstart: (() => void) | null = null;
  onend: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(readonly text: string) {}
}

function voice(name: string, lang: string, localService = true): SpeechSynthesisVoice {
  return { name, voiceURI: name, lang, localService, default: false };
}

const VOICES = [voice("Cloud", "en-US", false), voice("Ada", "en-GB"), voice("Kyoko", "ja-JP")];
let spoken: FakeUtterance[] = [];
const speech = {
  getVoices: () => VOICES,
  speak: (utterance: FakeUtterance) => spoken.push(utterance),
  cancel: vi.fn(),
};

beforeEach(() => {
  spoken = [];
  speech.cancel.mockReset();
  mocks.toast.mockReset();
  mocks.ui = { route: { kind: "thread", threadId: "a" }, selectedThreadId: "a" };
  vi.stubGlobal("SpeechSynthesisUtterance", FakeUtterance);
  Object.defineProperty(window, "speechSynthesis", { configurable: true, value: speech });
  resetReadAloudForTests();
});

afterEach(() => {
  cleanup();
  resetReadAloudForTests();
  vi.unstubAllGlobals();
  delete (window as unknown as { speechSynthesis?: unknown }).speechSynthesis;
});

function reply(text: string, itemId = "one") {
  return <ReadAloudButton threadId="a" itemId={itemId} text={text} />;
}

describe("reading a reply aloud", () => {
  it("speaks it piece by piece with the picked voice and speed", () => {
    setReadAloudPrefs({ voice: "Kyoko", rate: 1.5 });
    render(reply("**Fixed** it.\n\nTests pass."));
    fireEvent.click(screen.getByRole("button", { name: "Read aloud" }));
    expect(spoken.map((utterance) => utterance.text)).toEqual(["Fixed it."]);
    expect(spoken[0]?.voice?.name).toBe("Kyoko");
    expect(spoken[0]?.rate).toBe(1.5);

    act(() => spoken[0]?.onend?.());
    expect(spoken[1]?.text).toBe("Tests pass.");
    expect(screen.getByRole("button", { name: "Stop reading" })).toBeTruthy();
    act(() => spoken[1]?.onend?.());
    expect(screen.getByRole("button", { name: "Read aloud" })).toBeTruthy();
  });

  it("stops on a second press, and for another reply", () => {
    render(
      <>
        {reply("First.", "one")}
        {reply("Second.", "two")}
      </>,
    );
    const [first, second] = screen.getAllByRole("button", { name: "Read aloud" });
    fireEvent.click(first as HTMLElement);
    fireEvent.click(second as HTMLElement);
    expect(spoken.map((utterance) => utterance.text)).toEqual(["First.", "Second."]);
    // The first one's late end does not start anything.
    act(() => spoken[0]?.onend?.());
    expect(spoken).toHaveLength(2);

    fireEvent.click(screen.getByRole("button", { name: "Stop reading" }));
    expect(speech.cancel).toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Stop reading" })).toBeNull();
    // Being cancelled is not a failure.
    act(() => spoken[1]?.onerror?.());
    expect(mocks.toast).not.toHaveBeenCalled();
  });

  it("stops when another thread opens", () => {
    render(reply("Long story."));
    fireEvent.click(screen.getByRole("button", { name: "Read aloud" }));
    act(() => {
      mocks.ui = { route: { kind: "thread", threadId: "b" }, selectedThreadId: "b" };
      for (const listener of [...mocks.listeners]) listener();
    });
    expect(screen.getByRole("button", { name: "Read aloud" })).toBeTruthy();
    expect(mocks.listeners.size).toBe(0);
  });

  it("says so when the voice fails, or when there is only code", () => {
    render(reply("Words."));
    fireEvent.click(screen.getByRole("button", { name: "Read aloud" }));
    act(() => spoken[0]?.onerror?.());
    expect(mocks.toast).toHaveBeenCalledWith(expect.objectContaining({ variant: "error" }));

    cleanup();
    render(reply("```\nls\n```"));
    fireEvent.click(screen.getByRole("button", { name: "Read aloud" }));
    expect(mocks.toast).toHaveBeenLastCalledWith(expect.objectContaining({ variant: "info" }));
    expect(spoken).toHaveLength(1);
  });

  it("offers nothing where the device cannot speak", () => {
    vi.unstubAllGlobals();
    render(reply("Words."));
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("chooseVoice", () => {
  it("prefers a voice on this device for the language", () => {
    expect(chooseVoice(VOICES, null, "en-US")?.name).toBe("Ada");
    expect(chooseVoice(VOICES, null, "ja")?.name).toBe("Kyoko");
    // None here: the browser chooses.
    expect(chooseVoice(VOICES, null, "fr")).toBeNull();
    // Only a pick uses an online voice.
    expect(chooseVoice(VOICES, "Cloud", "en")?.name).toBe("Cloud");
    expect(chooseVoice(VOICES, "gone", "en")?.name).toBe("Ada");
  });
});
