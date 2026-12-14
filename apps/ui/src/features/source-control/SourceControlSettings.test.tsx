// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ localHostId: null, hosts: {}, connection: { status: "online" } }),
}));

vi.mock("@/features/harnesses/harnessStore", () => ({
  useHarnessVersions: () => undefined,
  useHarnesses: (selector: (state: unknown) => unknown) => selector({ rows: [] }),
}));

import { resetTextGenerationForTests } from "@/features/text-generation/textGenerationStore";
import { expectSkeletonLoad } from "@/test/loading";
import { SourceControlSettings, sourceControlSummary } from "./SourceControlSettings";

await ensureNamespaces(["issues", "pullRequests", "settings"]);

afterEach(cleanup);

describe("the Source control settings page", () => {
  beforeEach(() => {
    resetTextGenerationForTests({
      settings: {
        title: { mode: "coding_agent", harness: null, generator_id: null, model: null },
        source_control: {
          mode: "text_generator",
          harness: null,
          generator_id: "tg_1",
          model: "tiny-model",
          instructions: null,
        },
      },
      settingsLoaded: true,
      loaded: true,
      generators: [],
    });
  });

  it("describes the message model under its heading, not the title model", () => {
    render(<SourceControlSettings />);
    const summaries = [...document.querySelectorAll(".q-group > p.desc")].map(
      (node) => node.textContent,
    );
    expect(summaries).toContain("Messages are written by a text generator with tiny-model.");
    expect(summaries.some((text) => text?.includes("Titles are written"))).toBe(false);
    expect(document.body.textContent).not.toMatch(/Titles are written/);
  });

  it("says what non-Claude threads really need", () => {
    expect(
      sourceControlSummary({
        mode: "coding_agent",
        harness: null,
        generator_id: null,
        model: null,
        instructions: null,
      }),
    ).toBe(
      "Claude Code threads use Claude Code; other threads need a text generator, otherwise nothing is generated.",
    );
  });
});

describe("the Source control page while its setting is read", () => {
  it("draws the Messages group as placeholders, with no words", async () => {
    resetTextGenerationForTests({ settingsLoading: true, loaded: true, generators: [] });
    render(<SourceControlSettings />);
    await expectSkeletonLoad("Reading the setting…");
    // The group's fields in their `.q-field` shape.
    expect(document.querySelectorAll('[aria-busy="true"] .q-field').length).toBe(2);
  });
});
