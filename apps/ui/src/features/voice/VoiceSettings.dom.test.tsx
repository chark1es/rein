// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  app: { connection: { status: "offline" } },
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: mocks.request }),
  useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
  navigate: vi.fn(),
  pushToast: vi.fn(),
}));

import { resetTextGenerationForTests } from "@/features/text-generation/textGenerationStore";
import type { TextGenerator, TextGeneratorId } from "@/gen";
import { resetHostDictationForTests } from "./dictationStore";
import { VoiceSettings } from "./VoiceSettings";

await ensureNamespaces(["composer", "settings", "thread"]);

function generator(id: string, kind: TextGenerator["kind"]): TextGenerator {
  return {
    id: id as TextGeneratorId,
    name: id,
    kind,
    base_url: `https://${id}.example/v1`,
    model: "model",
    has_api_key: true,
  };
}

afterEach(() => {
  cleanup();
  resetTextGenerationForTests();
  resetHostDictationForTests();
});

describe("VoiceSettings", () => {
  it("renders the host form when generators are present, without an update loop", () => {
    // Before the fix the generator selector filtered inside the store read, so
    // every snapshot was a new array: React threw "Maximum update depth
    // exceeded" and the page stayed blank on every platform.
    resetTextGenerationForTests({
      loaded: true,
      generators: [generator("whisper", "open_ai_compatible"), generator("claude", "anthropic")],
    });
    resetHostDictationForTests({
      loaded: true,
      settings: { generator_id: "whisper" as TextGeneratorId, model: "whisper-1", language: null },
    });
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      render(<VoiceSettings />);
      expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();
      // The host form is up: its model field shows the saved model.
      expect(screen.getByDisplayValue("whisper-1")).toBeTruthy();
      const loops = errors.mock.calls.filter((call) =>
        call.some((part) => /getSnapshot|Maximum update depth/.test(String(part))),
      );
      expect(loops).toEqual([]);
    } finally {
      errors.mockRestore();
    }
  });
});
