// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { installPopupStubs } from "@/test/popups";

import { resetFavoritesForTest } from "./favorites";
import { type ModelProvider, ModelSelector } from "./ModelSelector";

await ensureNamespaces(["composer"]);

beforeAll(installPopupStubs);
beforeEach(() => {
  window.localStorage.clear();
  resetFavoritesForTest();
});
afterEach(cleanup);

const PROVIDERS: ModelProvider[] = [
  {
    key: "claude_code",
    harness: "claude_code",
    label: "Claude Code",
    groups: [
      {
        key: "harness",
        label: "",
        options: [
          { id: "model-a", label: "Model A" },
          { id: "model-b", label: "Model B" },
        ],
      },
    ],
  },
  {
    key: "codex",
    harness: "codex",
    label: "Codex",
    groups: [{ key: "harness", label: "", options: [{ id: "gpt-x", label: "GPT X" }] }],
  },
  {
    key: "acp:fixed",
    harness: "acp",
    label: "Fixed agent",
    disabled: true,
    disabledHint: "Fixed agent runs in its own folder, so it can't start a chat.",
    groups: [{ key: "harness", label: "", options: [{ id: "agent-model" }] }],
  },
];

function renderSelector(overrides: Partial<Parameters<typeof ModelSelector>[0]> = {}) {
  const props = {
    providers: PROVIDERS,
    provider: "claude_code",
    value: "model-a",
    onPick: vi.fn(),
    efforts: ["low", "high"],
    effort: null,
    onEffort: vi.fn(),
    label: "Model",
    ...overrides,
  };
  render(<ModelSelector {...props} />);
  return props;
}

function openPanel() {
  fireEvent.click(screen.getByRole("button", { name: /^Model:/ }));
}

const panelOpen = () => document.querySelector("[data-model-selector]") !== null;

describe("ModelSelector", () => {
  it("names the harness, model and level on its trigger", () => {
    renderSelector({ effort: "high" });
    const trigger = screen.getByRole("button", { name: /^Model:/ });
    expect(trigger.textContent).toContain("Model A");
    expect(trigger.textContent).toContain("High");
    expect(trigger.getAttribute("title")).toBe("Claude Code · Model A · High");
  });

  it("opens on the chosen harness; another harness's model picks both", async () => {
    const props = renderSelector();
    openPanel();
    expect(screen.getByRole("button", { name: "Claude Code" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "Codex" }));
    fireEvent.click(screen.getByRole("option", { name: /GPT X/ }));
    expect(props.onPick).toHaveBeenCalledWith("codex", "gpt-x", "harness");
    await waitFor(() => expect(panelOpen()).toBe(false));
  });

  it("shows why an agent can't be chosen and ignores picks from it", () => {
    const props = renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Fixed agent" }));
    expect(screen.getAllByText(/can't start a chat/).some((node) => node.tagName === "P")).toBe(
      true,
    );
    fireEvent.click(screen.getByRole("option", { name: /agent-model/ }));
    expect(props.onPick).not.toHaveBeenCalled();
  });

  it("changes the level without closing", () => {
    const props = renderSelector();
    openPanel();
    const levels = screen.getByRole("group", { name: "Reasoning effort" });
    // Only the levels the model names: no "Default" placeholder level.
    expect(levels.textContent).toBe("LowHigh");
    fireEvent.click(screen.getByRole("button", { name: "High" }));
    expect(props.onEffort).toHaveBeenCalledWith("high");
    expect(panelOpen()).toBe(true);
  });

  it("offers Standard or Fast only when the model has a fast tier", () => {
    const onChange = vi.fn();
    const { unmount } = render(
      <ModelSelector
        providers={PROVIDERS}
        provider="claude_code"
        value="model-a"
        onPick={vi.fn()}
        efforts={[]}
        effort={null}
        onEffort={vi.fn()}
        label="Model"
        fast={{ offered: true, value: false, onChange }}
      />,
    );
    openPanel();
    expect(screen.getByText("This model has no reasoning levels.")).toBeTruthy();
    fireEvent.click(screen.getByRole("radio", { name: /Fast/ }));
    expect(onChange).toHaveBeenCalledWith(true);
    unmount();

    renderSelector({ fast: { offered: false, value: false, onChange } });
    openPanel();
    expect(screen.queryByRole("radio", { name: /Fast/ })).toBeNull();
  });

  it("stars a model without picking it, and picks a favourite with Ctrl+1", async () => {
    const props = renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Add Model B to favorites" }));
    expect(props.onPick).not.toHaveBeenCalled();
    expect(panelOpen()).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "Favorites" }));
    expect(screen.getByRole("option", { name: /Model B/ }).textContent).toContain("Claude Code");

    fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
      key: "1",
      ctrlKey: true,
    });
    expect(props.onPick).toHaveBeenCalledWith("claude_code", "model-b", "harness");
    await waitFor(() => expect(panelOpen()).toBe(false));
  });

  it("opens in the search, and the rail is one tab stop walked with the arrows", async () => {
    renderSelector();
    openPanel();
    await waitFor(() =>
      expect(document.activeElement?.getAttribute("aria-label")).toBe("Search Claude Code models"),
    );
    const rail = screen.getByRole("toolbar", { name: "Harnesses" });
    const stops = Array.from(rail.querySelectorAll("button")).filter(
      (button) => button.tabIndex === 0,
    );
    expect(stops.map((button) => button.getAttribute("aria-label"))).toEqual(["Claude Code"]);

    const claude = screen.getByRole("button", { name: "Claude Code" });
    claude.focus();
    fireEvent.keyDown(claude, { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Codex" }));
    fireEvent.click(document.activeElement as Element);
    await waitFor(() =>
      expect(document.activeElement?.getAttribute("aria-label")).toBe("Search Codex models"),
    );
  });

  it("lists an unavailable harness's models as unavailable", () => {
    renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Fixed agent" }));
    expect(screen.getByRole("option", { name: /agent-model/ }).getAttribute("aria-disabled")).toBe(
      "true",
    );
  });

  it("numbers only favourites that can be picked here, by the key's position", async () => {
    window.localStorage.setItem(
      "rein.modelFavorites.v1",
      JSON.stringify([
        { provider: "acp:fixed", model: "agent-model" },
        { provider: "codex", model: "gpt-x" },
      ]),
    );
    resetFavoritesForTest();
    const props = renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Favorites" }));
    const agentRow = screen.getByRole("option", { name: /agent-model/ });
    expect(agentRow.getAttribute("aria-disabled")).toBe("true");
    expect(agentRow.querySelector("kbd")).toBeNull();
    expect(screen.getByRole("option", { name: /GPT X/ }).textContent).toMatch(/1/);

    // AZERTY: the key printed 1 sends "&" without Shift, "1" with it.
    fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
      key: "1",
      code: "Digit1",
      ctrlKey: true,
      shiftKey: true,
    });
    expect(props.onPick).toHaveBeenCalledWith("codex", "gpt-x", "harness");
    await waitFor(() => expect(panelOpen()).toBe(false));
  });

  it("leaves the keypad's arrows to the search when NumLock is off", () => {
    window.localStorage.setItem(
      "rein.modelFavorites.v1",
      JSON.stringify([{ provider: "codex", model: "gpt-x" }]),
    );
    resetFavoritesForTest();
    const props = renderSelector();
    openPanel();
    fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
      key: "End",
      code: "Numpad1",
      ctrlKey: true,
    });
    expect(props.onPick).not.toHaveBeenCalled();
    // NumLock on, with Shift flipping the key to its arrow (X11): still a digit.
    fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
      key: "End",
      code: "Numpad1",
      ctrlKey: true,
      shiftKey: true,
      modifierNumLock: true,
    });
    expect(props.onPick).toHaveBeenCalledWith("codex", "gpt-x", "harness");
  });

  it("opens on the first harness there is when the chosen one has no tab", async () => {
    renderSelector({ provider: "claude_code", providers: PROVIDERS.slice(1) });
    openPanel();
    expect(screen.getByRole("button", { name: "Codex" }).getAttribute("aria-pressed")).toBe("true");
    await waitFor(() =>
      expect(document.activeElement?.getAttribute("aria-label")).toBe("Search Codex models"),
    );
  });

  it("says when the stars are all under other harnesses", () => {
    window.localStorage.setItem(
      "rein.modelFavorites.v1",
      JSON.stringify([{ provider: "antigravity", model: "x" }]),
    );
    resetFavoritesForTest();
    renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Favorites" }));
    expect(screen.getByText("No favorites here yet.")).toBeTruthy();
  });

  it("drops a star left on the old Default placeholder", () => {
    window.localStorage.setItem(
      "rein.modelFavorites.v1",
      JSON.stringify([
        { provider: "claude_code", model: "default" },
        { provider: "claude_code", model: " Default " },
      ]),
    );
    resetFavoritesForTest();
    renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Favorites" }));
    // Nothing is left to show or to answer Ctrl+1.
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    expect(screen.getByText(/Star a model/)).toBeTruthy();
  });

  it("tells apart two models with one name by their ids", () => {
    renderSelector({
      providers: [
        {
          key: "codex",
          harness: "codex",
          label: "Codex",
          groups: [
            {
              key: "harness",
              label: "",
              options: [
                { id: "gpt-x-2026", label: "GPT X" },
                { id: "gpt-x-2027", label: "GPT X" },
              ],
            },
          ],
        },
      ],
      provider: "codex",
      value: "gpt-x-2026",
    });
    openPanel();
    expect(screen.getByRole("option", { name: /gpt-x-2026/ })).toBeTruthy();
    expect(screen.getByRole("option", { name: /gpt-x-2027/ })).toBeTruthy();
  });

  it("says how to fill an empty Favorites tab", () => {
    renderSelector();
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Favorites" }));
    expect(screen.getByText(/Star a model to keep it here/)).toBeTruthy();
  });
});
