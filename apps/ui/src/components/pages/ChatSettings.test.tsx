// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import {
  followUpBehavior,
  multilineEnter,
  setFollowUpBehavior,
  setMultilineEnter,
} from "@/lib/chatSettings";
import { setToolCallMode, toolCallMode } from "@/lib/toolCallMode";

import { SettingsPage } from "./SettingsPage";

beforeEach(() => {
  window.localStorage.clear();
  setFollowUpBehavior("queue");
  setMultilineEnter(false);
  setToolCallMode("all");
});

afterEach(() => {
  cleanup();
  setFollowUpBehavior("queue");
  setMultilineEnter(false);
  setToolCallMode("all");
});

describe("chat settings", () => {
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
