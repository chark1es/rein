// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { requestComposerPicker } from "@/lib/composerPickers";
import { ensureNamespaces } from "@/lib/i18n";

import { installPopupStubs, stubPhoneLayout } from "@/test/popups";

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

function StatefulPicker() {
  const [value, setValue] = useState("model-a");
  return (
    <ModelSelector
      providers={PROVIDERS}
      provider="claude_code"
      value={value}
      onPick={(_, model) => setValue(model)}
      efforts={value === "model-b" ? ["high"] : ["low"]}
      effort={null}
      onEffort={vi.fn()}
      label="Model"
      chordActive
    />
  );
}

describe("ModelSelector", () => {
  it("keeps the clicked option active and updates reasoning until Escape returns focus", async () => {
    render(<StatefulPicker />);
    const trigger = screen.getByRole("button", { name: /^Model:/ });
    openPanel();
    const search = screen.getByRole("combobox");
    await waitFor(() => expect(document.activeElement).toBe(search));
    fireEvent.change(search, { target: { value: "Model" } });
    const row = screen.getByRole("option", { name: /Model B/ });
    await act(async () => fireEvent.click(row));
    expect(panelOpen()).toBe(true);
    expect(row.hasAttribute("data-current")).toBe(true);
    expect(row.getAttribute("aria-selected")).toBe("true");
    expect(search.getAttribute("aria-activedescendant")).toBe(row.id);
    expect(document.activeElement).toBe(search);
    expect(screen.getByRole("group", { name: "Reasoning effort" }).textContent).toBe("High");
    expect((search as HTMLInputElement).value).toBe("Model");
    fireEvent.keyDown(search, { key: "Escape" });
    await waitFor(() => expect(panelOpen()).toBe(false));
    await waitFor(() => expect(document.activeElement).toBe(trigger));
  });

  it("opens from the chord, accepts repeated arrow and Enter picks, and toggles shut", async () => {
    render(<StatefulPicker />);
    act(() => {
      expect(requestComposerPicker("model")).toBe(true);
    });
    const search = screen.getByRole("combobox");
    await waitFor(() => expect(document.activeElement).toBe(search));
    for (const [key, name] of [
      ["ArrowDown", /Model B/],
      ["ArrowUp", /Model A/],
    ] as const) {
      fireEvent.keyDown(search, { key });
      await act(async () => fireEvent.keyDown(search, { key: "Enter" }));
      const current = screen.getByRole("option", { name, selected: true });
      expect(current.hasAttribute("data-current")).toBe(true);
      expect(document.activeElement).toBe(search);
    }
    fireEvent.click(screen.getByRole("button", { name: /^Model:/ }));
    await waitFor(() => expect(panelOpen()).toBe(false));
  });

  it("dismisses on an outside click after choosing", async () => {
    render(<StatefulPicker />);
    openPanel();
    await act(async () => fireEvent.click(screen.getByRole("option", { name: /Model B/ })));
    expect(panelOpen()).toBe(true);
    fireEvent.pointerDown(document.body, { button: 0, pointerType: "mouse" });
    fireEvent.pointerUp(document.body, { button: 0, pointerType: "mouse" });
    fireEvent.click(document.body);
    await waitFor(() => expect(panelOpen()).toBe(false));
  });

  it("keeps a tapped model focused in the phone sheet until Done", async () => {
    stubPhoneLayout(true);
    try {
      render(<StatefulPicker />);
      const trigger = screen.getByRole("button", { name: /^Model:/ });
      openPanel();
      const panel = await screen.findByRole("dialog", { name: "Model" });
      expect(panel.getAttribute("data-presentation")).toBe("sheet");
      // A swipe on the header must reach the SDK's scroll-snap viewport.
      expect(panel.classList.contains("data-[driver=scroll-snap]:overscroll-auto!")).toBe(true);
      const row = within(panel).getByRole("option", { name: /Model B/ });
      await act(async () => {
        fireEvent.pointerDown(row, { pointerType: "touch" });
        fireEvent.click(row);
      });
      expect(row.getAttribute("aria-checked")).toBe("true");
      expect(document.activeElement).toBe(row);
      fireEvent.keyDown(row, { key: "ArrowUp" });
      const search = within(panel).getByRole("combobox");
      expect(document.activeElement).toBe(search);
      fireEvent.keyDown(search, { key: "Enter" });
      expect(
        within(panel)
          .getByRole("option", { name: /Model A/ })
          .getAttribute("aria-checked"),
      ).toBe("true");
      fireEvent.click(within(panel).getByRole("button", { name: "Done" }));
      await waitFor(() => expect(trigger.getAttribute("aria-expanded")).toBe("false"));
    } finally {
      stubPhoneLayout(false);
    }
  });

  it("marks a custom alias as current and keeps the search editable", async () => {
    render(<StatefulPicker />);
    openPanel();
    const search = screen.getByRole("combobox");
    fireEvent.change(search, { target: { value: "custom-id" } });
    const alias = screen.getByRole("option", { name: /Use “custom-id”/ });
    await act(async () => {
      fireEvent.click(alias);
    });
    expect(alias.getAttribute("aria-checked")).toBe("true");
    expect(alias.querySelector(".lucide-check")).not.toBeNull();
    fireEvent.change(search, { target: { value: "other-id" } });
    expect(
      screen.getByRole("option", { name: /Use “other-id”/ }).getAttribute("aria-checked"),
    ).toBe("false");
  });

  it("names the harness, model and level on its trigger", () => {
    renderSelector({ effort: "high" });
    const trigger = screen.getByRole("button", { name: /^Model:/ });
    expect(trigger.textContent).toContain("Model A");
    expect(trigger.textContent).toContain("High");
    expect(trigger.getAttribute("aria-description")).toBe("Claude Code · Model A · High");
  });

  it("opens on the chosen harness; another harness's model picks both", async () => {
    const props = renderSelector();
    openPanel();
    expect(screen.getByRole("button", { name: "Claude Code" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "Codex" }));
    await act(async () => {
      fireEvent.click(screen.getByRole("option", { name: /GPT X/ }));
    });
    expect(props.onPick).toHaveBeenCalledWith("codex", "gpt-x", "harness");
    expect(panelOpen()).toBe(true);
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

    await act(async () => {
      fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
        key: "1",
        ctrlKey: true,
      });
    });
    expect(props.onPick).toHaveBeenCalledWith("claude_code", "model-b", "harness");
    expect(panelOpen()).toBe(true);
  });

  it("moves the active option with a favorite shortcut", async () => {
    render(<StatefulPicker />);
    openPanel();
    fireEvent.click(screen.getByRole("button", { name: "Add Model B to favorites" }));
    const search = screen.getByRole("combobox");
    await waitFor(() => expect(document.activeElement).toBe(search));
    fireEvent.keyDown(search, { key: "1", ctrlKey: true });
    const row = screen.getByRole("option", { name: /Model B/ });
    expect(row.getAttribute("aria-checked")).toBe("true");
    expect(search.getAttribute("aria-activedescendant")).toBe(row.id);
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
    await act(async () => {
      fireEvent.keyDown(document.querySelector("[data-model-selector]") as Element, {
        key: "1",
        code: "Digit1",
        ctrlKey: true,
        shiftKey: true,
      });
    });
    expect(props.onPick).toHaveBeenCalledWith("codex", "gpt-x", "harness");
    expect(panelOpen()).toBe(true);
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
