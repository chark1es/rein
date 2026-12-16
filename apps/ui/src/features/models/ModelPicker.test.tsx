// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { PermissionPicker } from "@/components/thread/PermissionPicker";
import { ensureNamespaces } from "@/lib/i18n";
import { threadModeChoices } from "@/lib/threadControls";
import { installPopupStubs } from "@/test/popups";

import { type ModelPickerGroup, ModelPickerList } from "./ModelPicker";

await ensureNamespaces(["composer"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

const GROUPS: ModelPickerGroup[] = [
  {
    key: "claude_code",
    label: "Claude Code",
    options: [
      { id: "default", label: "Default (Model A)" },
      { id: "model-a", label: "Model A" },
    ],
  },
  { key: "proxy", label: "Through CLIProxyAPI", options: [{ id: "routed-x" }] },
];

const visibleOptions = () =>
  screen
    .getAllByRole("option")
    .filter((row) => !row.closest("[hidden]"))
    .map((row) => row.textContent ?? "");

describe("ModelPickerList", () => {
  const renderList = (onPick = vi.fn()) => {
    render(<ModelPickerList label="Model" groups={GROUPS} value="" onPick={onPick} />);
    return screen.getByRole("combobox", { name: "Model" });
  };

  it("uses touch pointerdown even when WebKit sends a plain mouse click", () => {
    renderList();
    const row = screen.getByRole("option", { name: /routed-x/ });
    fireEvent.pointerDown(row, { pointerType: "touch" });
    fireEvent(row, new MouseEvent("click", { bubbles: true }));
    expect(document.activeElement).toBe(row);
  });

  it("lets the first printable key after a tap go straight to search", () => {
    const search = renderList();
    const row = screen.getByRole("option", { name: /routed-x/ });
    act(() => row.focus());
    fireEvent.keyDown(row, { key: "k", ctrlKey: true });
    expect(document.activeElement).toBe(row);
    expect(fireEvent.keyDown(row, { key: "K", shiftKey: true })).toBe(true);
    expect(document.activeElement).toBe(search);
  });

  it("lists each provider's models under its name", () => {
    renderList();
    const claude = screen.getByRole("group", { name: "Claude Code" });
    expect(within(claude).getAllByRole("option")).toHaveLength(2);
    expect(
      within(screen.getByRole("group", { name: "Through CLIProxyAPI" })).getByRole("option")
        .textContent,
    ).toContain("routed-x");
  });

  it("finds a model by its id as well as its name", () => {
    const search = renderList();
    fireEvent.change(search, { target: { value: "model-a" } });
    expect(visibleOptions().some((text) => text.includes("Model A"))).toBe(true);
    expect(visibleOptions().some((text) => text.includes("routed-x"))).toBe(false);
  });

  it("reports the group a model came from", () => {
    const onPick = vi.fn();
    renderList(onPick);
    fireEvent.click(screen.getByRole("option", { name: /routed-x/ }));
    expect(onPick).toHaveBeenCalledWith("routed-x", "proxy");
  });

  it("offers a typed id only when nothing matches it exactly", () => {
    const search = renderList();
    fireEvent.change(search, { target: { value: "model-a" } });
    expect(screen.queryByRole("option", { name: /Use “model-a”/ })).toBeNull();
    fireEvent.change(search, { target: { value: "model-z" } });
    // Two providers: one row each, so the id goes to the one meant.
    expect(screen.getAllByRole("option", { name: /Use “model-z”/ })).toHaveLength(2);
  });

  it("never offers the old default placeholder as a model id", () => {
    const search = renderList();
    for (const typed of ["default", " Default "]) {
      fireEvent.change(search, { target: { value: typed } });
      expect(screen.queryByRole("option", { name: /Use “/ })).toBeNull();
    }
  });
});

describe("PermissionPicker", () => {
  it("moves along the row with Left and Right and names the mode in focus", () => {
    render(
      <PermissionPicker
        modes={threadModeChoices("claude_code")}
        value="approval_required"
        onChange={vi.fn()}
        open
      />,
    );
    const row = screen.getByRole("group", { name: "Permission mode" });
    const [first, second] = within(row).getAllByRole("menuitemradio");
    if (!first || !second) throw new Error("no modes");
    act(() => first.focus());
    fireEvent.keyDown(first, { key: "ArrowRight" });
    expect(document.activeElement).toBe(second);
    // The focused mode is named under the row (each segment also carries it as its description).
    const shown = document.querySelector("[data-mode-hints] [data-shown]");
    expect(shown?.textContent).toContain("Edits files on its own; asks before commands.");
    fireEvent.keyDown(second, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(first);
  });

  it("keeps every hint in the box so hovering a short one cannot resize the menu", () => {
    render(
      <PermissionPicker
        modes={threadModeChoices("claude_code")}
        value="approval_required"
        onChange={vi.fn()}
        open
      />,
    );
    const hints = document.querySelector("[data-mode-hints]");
    if (!hints) throw new Error("no hint box");
    const cells = () => Array.from(hints.children);
    const count = cells().length;
    expect(count).toBe(threadModeChoices("claude_code").length);
    const row = screen.getByRole("group", { name: "Permission mode" });
    const plan = within(row).getByRole("menuitemradio", { name: "Plan" });
    fireEvent.pointerEnter(plan);
    // The same cells stay laid out; only which one is visible changes.
    expect(cells()).toHaveLength(count);
    const visible = cells().filter((cell) => !cell.classList.contains("invisible"));
    expect(visible).toHaveLength(1);
    expect(visible[0]?.textContent).toContain("Reads and plans; changes nothing.");
    fireEvent.pointerLeave(plan);
    expect(cells()).toHaveLength(count);
  });
});
