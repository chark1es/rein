// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

/** What the computer's daemon answers: its settings, or nothing yet. */
const daemon = vi.hoisted(() => ({
  settings: null as unknown,
  client: {
    request: (body: { type: string }): Promise<unknown> => {
      if (daemon.settings === null) return new Promise(() => undefined);
      if (body.type === "get_text_generation_settings") {
        return Promise.resolve({ type: "text_generation_settings", settings: daemon.settings });
      }
      if (body.type === "list_text_generators") {
        return Promise.resolve({ type: "text_generators", generators: [] });
      }
      return new Promise(() => undefined);
    },
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => daemon.client,
  // One computer, in front: Settings reaches it through the scope (ADR-159).
  clientFor: () => daemon.client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({ connection: { status: "online" }, daemonMachineId: null }),
  getState: () => ({ focus: "local", machines: {} }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      localHostId: null,
      hosts: {},
      connection: { status: "online" },
      focus: "local",
      machines: {},
    }),
}));

vi.mock("@/features/harnesses/harnessStore", () => {
  const state = { loaded: true, rows: [] };
  const one = {
    useHarnessVersions: () => undefined,
    useHarnesses: (selector: (value: unknown) => unknown) => selector(state),
    getHarnessState: () => state,
    subscribeHarnesses: () => () => undefined,
    loadHarnessVersions: async () => undefined,
  };
  return {
    ...one,
    frontHarnessStore: one,
    createHarnessStore: () => one,
    harnessStoreOf: () => one,
    useHarnessStoreOf: () => one,
  };
});

import { resetScopedResourcesForTests } from "@/features/settingsScope/resource";
import { resetComputerStoresForTests } from "@/features/settingsScope/ScopedPage";
import { resetTextGenerationForTests } from "@/features/text-generation/textGenerationStore";
import { expectHeldGroup } from "@/test/loading";
import { SourceControlSettings, sourceControlSummary } from "./SourceControlSettings";

await ensureNamespaces(["issues", "pullRequests", "settings"]);

afterEach(() => {
  cleanup();
  resetComputerStoresForTests();
  resetScopedResourcesForTests();
  daemon.settings = null;
});

describe("the Source control settings page", () => {
  beforeEach(() => {
    daemon.settings = {
      title: { mode: "coding_agent", harness: null, generator_id: null, model: null },
      source_control: {
        mode: "text_generator",
        harness: null,
        generator_id: "tg_1",
        model: "tiny-model",
        instructions: null,
      },
    };
  });

  it("describes the message model under its heading, not the title model", async () => {
    render(<SourceControlSettings />);
    const heading = await screen.findByRole("heading", { name: "Commit & PR messages" });
    const group = heading.closest(".q-group") as HTMLElement;
    // Text generator is chosen: the group names this computer's generator field.
    expect(group.querySelector(".q-savebar")).not.toBeNull();
    expect(
      group.querySelector(".q-segmented [aria-checked='true'], [role='radio'][aria-checked='true']")
        ?.textContent,
    ).toBe("Text generator");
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
  it("draws the Messages group in its own words, its choice neither said nor changeable", async () => {
    resetTextGenerationForTests({ settingsLoading: true, loaded: true, generators: [] });
    render(<SourceControlSettings />);
    const group = screen.getByText("Commit & PR messages").closest(".q-group") as HTMLElement;
    // Its rows are the real ones, so nothing moves when the setting is in.
    expect(group.textContent).toContain("Who writes messages");
    expect(group.querySelector(".q-savebar")).not.toBeNull();
    // The mode drawn is a stand-in: nobody is told it is the one in use.
    expect(screen.queryByRole("radio", { name: "Coding agent" })).toBeNull();
    await expectHeldGroup("Reading the setting…", group);
  });
});
