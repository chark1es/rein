// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  client: { voiceWords: true } as { voiceWords: boolean },
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ ...mocks.client, request: mocks.request }),
}));

import { setFillersRemoved } from "./fillerWords";
import { type PolishCallbacks, polishDictation } from "./polish";
import type { DictationCallbacks } from "./session";

const project = { host: "atlas", path: "/srv/api" };
const spellings = [{ word: "PostgreSQL", heard: ["post gress"] }];

function words(generator: string | null) {
  return {
    type: "voice_words",
    view: { spellings, cleanup: { generator_id: generator, model: null } },
  };
}

function callbacks() {
  return {
    onPhase: vi.fn(),
    onText: vi.fn(),
    onFailure: vi.fn(),
    onCleanupFailed: vi.fn(),
  } satisfies PolishCallbacks;
}

/** A session whose engine answers when the test says so. */
function session(out: PolishCallbacks, target: typeof project | null = project) {
  let engine: DictationCallbacks | null = null;
  const inner = { finish: vi.fn(), discard: vi.fn(), suspend: vi.fn() };
  const running = polishDictation(
    (given) => {
      engine = given;
      return inner;
    },
    { language: "en", project: target },
    out,
  );
  return { running, inner, hear: (text: string) => engine?.onText(text) };
}

async function settle() {
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
}

beforeEach(() => {
  mocks.request.mockReset();
  mocks.client.voiceWords = true;
});

afterEach(() => setFillersRemoved(true));

describe("polishDictation", () => {
  it("applies the project's spellings and calls no model while cleanup is off", async () => {
    mocks.request.mockResolvedValue(words(null));
    const out = callbacks();
    const { hear } = session(out);
    await settle();
    hear("Um, move it to post gress");
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("Move it to PostgreSQL");
    expect(mocks.request).toHaveBeenCalledTimes(1);
    expect(mocks.request).toHaveBeenCalledWith(
      { type: "voice_words", request: { type: "get", host: "atlas", path: "/srv/api" } },
      expect.anything(),
    );
  });

  it("sends the tidied text to the picked cleanup model", async () => {
    mocks.request.mockImplementation(async (body: { request: { type: string } }) =>
      body.request.type === "get"
        ? words("gen-clean")
        : { type: "transcription", text: "Move it to post gress." },
    );
    const out = callbacks();
    const { hear } = session(out);
    await settle();
    hear("uh move it to post gress");
    expect(out.onPhase).toHaveBeenLastCalledWith("transcribing");
    await settle();
    expect(mocks.request).toHaveBeenLastCalledWith(
      {
        type: "voice_words",
        request: { type: "clean", text: "move it to PostgreSQL", path: "/srv/api" },
      },
      expect.anything(),
    );
    // The model's own misspelling is put right too.
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("Move it to PostgreSQL.");
  });

  it("keeps the words when the cleanup model fails", async () => {
    mocks.request.mockImplementation(async (body: { request: { type: string } }) => {
      if (body.request.type === "get") return words("gen-clean");
      throw new Error("no answer");
    });
    const out = callbacks();
    const { hear } = session(out);
    await settle();
    hear("ship it");
    await settle();
    expect(out.onCleanupFailed).toHaveBeenCalledTimes(1);
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("ship it");
  });

  it("keeps the words when the connection drops during cleanup", async () => {
    mocks.request.mockImplementation((body: { request: { type: string } }) =>
      body.request.type === "get" ? Promise.resolve(words("gen-clean")) : new Promise(() => {}),
    );
    const out = callbacks();
    const { hear, running, inner } = session(out);
    await settle();
    hear("ship it");
    running.suspend();
    expect(inner.suspend).not.toHaveBeenCalled();
    expect(out.onCleanupFailed).toHaveBeenCalledWith(null);
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("ship it");
  });

  it("adds nothing after a discard during cleanup", async () => {
    let answer: (value: unknown) => void = () => undefined;
    mocks.request.mockImplementation((body: { request: { type: string } }) =>
      body.request.type === "get"
        ? Promise.resolve(words("gen-clean"))
        : new Promise((resolve) => {
            answer = resolve;
          }),
    );
    const out = callbacks();
    const { hear, running, inner } = session(out);
    await settle();
    hear("never mind");
    running.discard();
    answer({ type: "transcription", text: "Never mind." });
    await settle();
    expect(inner.discard).toHaveBeenCalled();
    expect(out.onText).not.toHaveBeenCalled();
  });

  it("asks an older host nothing and still answers at once", () => {
    mocks.client.voiceWords = false;
    const out = callbacks();
    session(out).hear("um ship it");
    expect(mocks.request).not.toHaveBeenCalled();
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("ship it");
  });

  it("leaves fillers in when this device keeps them", () => {
    setFillersRemoved(false);
    const out = callbacks();
    session(out, null).hear("um ship it");
    expect(out.onText).toHaveBeenCalledExactlyOnceWith("um ship it");
  });
});
