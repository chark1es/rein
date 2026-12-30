// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { readPromptInstructions, readPromptModel } from "@/features/text-generation/promptModel";
import { resetTextGenerationForTests } from "@/features/text-generation/textGenerationStore";
import {
  followUpBehavior,
  multilineEnter,
  setFollowUpBehavior,
  setMultilineEnter,
} from "@/lib/chatSettings";
import { ensureNamespaces } from "@/lib/i18n";
import { setToolCallMode, toolCallMode } from "@/lib/toolCallMode";

import { SettingsPage } from "./SettingsPage";

await ensureNamespaces([
  "commands",
  "composer",
  "dialogs",
  "issues",
  "memory",
  "pullRequests",
  "settings",
  "thread",
  "library",
]);

beforeEach(() => {
  window.localStorage.clear();
  setFollowUpBehavior("queue");
  setMultilineEnter(false);
  setToolCallMode("all");
});

afterEach(() => {
  cleanup();
  resetTextGenerationForTests();
  setFollowUpBehavior("queue");
  setMultilineEnter(false);
  setToolCallMode("all");
});

describe("chat settings", () => {
  it("edits, persists and restores the enhancement prompt independently of the model", () => {
    const view = render(<SettingsPage section="chat" />);
    const editor = () =>
      screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Enhancement prompt" });
    const original = editor().value;
    expect(original).toContain("Generate an enhanced version");
    expect(original.endsWith(`\n\n\${userinput}`)).toBe(true);
    fireEvent.change(editor(), { target: { value: `\${userinput} \${userinput}` } });
    expect(editor().getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("alert").textContent).toContain("only once");
    const custom = "Use short sentences.\nKeep file paths intact.";
    fireEvent.change(editor(), { target: { value: custom } });
    expect(readPromptInstructions(null)).toBe(custom);
    expect(readPromptInstructions("another")).toBeNull();
    expect(readPromptModel(null)).toBeNull();
    view.unmount();
    render(<SettingsPage section="chat" />);
    expect(editor().value).toBe(custom);
    fireEvent.click(screen.getByRole("button", { name: "Restore default prompt" }));
    expect(editor().value).toBe(original);
    expect(readPromptInstructions(null)).toBeNull();
    fireEvent.change(editor(), { target: { value: "  " } });
    fireEvent.blur(editor());
    expect(editor().value).toBe(original);
    expect(readPromptInstructions(null)).toBeNull();
  });

  it("pins a prompt model on this machine and can return to the current selection", async () => {
    resetTextGenerationForTests({
      generators: [
        {
          id: "gen",
          name: "Local",
          kind: "open_ai_compatible",
          base_url: "http://localhost",
          model: "writer",
          has_api_key: false,
        },
      ],
    });
    render(<SettingsPage section="chat" />);
    fireEvent.click(
      screen.getByRole("combobox", { name: "Enhancement model: Current chat model" }),
    );
    fireEvent.click(await screen.findByRole("option", { name: /writer/ }));
    expect(readPromptModel(null)).toEqual({ generator_id: "gen", model: "writer" });
    expect(readPromptModel("another")).toBeNull();
    fireEvent.click(screen.getByRole("combobox", { name: "Enhancement model: writer" }));
    fireEvent.click(await screen.findByRole("option", { name: "Current chat model" }));
    expect(readPromptModel(null)).toBeNull();
  });

  it("remembers the follow-up behaviour this device sends with", () => {
    render(<SettingsPage section="chat" />);

    const steer = screen.getByRole("radio", { name: "Steer" });
    expect(steer.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(steer);
    expect(steer.getAttribute("aria-checked")).toBe("true");
    expect(followUpBehavior()).toBe("steer");

    fireEvent.click(screen.getByRole("radio", { name: "Queue" }));
    expect(followUpBehavior()).toBe("queue");
  });

  it("offers the multiline Enter switch and persists it", () => {
    render(<SettingsPage section="chat" />);

    const toggle = screen.getByRole("switch", { name: "Enter inserts a new line" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    expect(multilineEnter()).toBe(true);
    expect(toggle.getAttribute("aria-checked")).toBe("true");
  });

  it("picks how much of the agent's work this device shows", async () => {
    render(<SettingsPage section="chat" />);

    fireEvent.click(screen.getByRole("combobox", { name: /Tool calls in chat: Show all/ }));
    fireEvent.click(await screen.findByRole("option", { name: "Zen" }));
    expect(toolCallMode()).toBe("zen");
    expect(window.localStorage.getItem("rein.chat.toolCalls")).toBe("zen");
  });
});
