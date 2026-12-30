// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

// The app sets up translations in main.tsx; a component test loads them itself.
import "@/lib/i18n";

import { ComposerMenu, type ComposerMenuRow, MENU_PAGE } from "./ComposerMenu";

await ensureNamespaces(["composer"]);

const rows: ComposerMenuRow[] = [{ kind: "file", id: "src/main.ts", path: "src/main.ts" }];

/** jsdom has no layout: give the popover and its parent the boxes a browser would. */
function stubLayout({
  width,
  height,
  parent,
}: {
  width: number;
  height: number;
  parent: { left: number; top: number; width: number; height: number };
}): void {
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.classList.contains("q-comp-menu") ? width : 0;
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.classList.contains("q-comp-menu") ? height : 0;
  });
  // The menu places itself against `offsetParent`; without layout jsdom
  // reports none, so point it at the page and give the page the parent box.
  vi.spyOn(HTMLElement.prototype, "offsetParent", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.classList.contains("q-comp-menu") ? document.body : null;
  });
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this === document.body) {
      return {
        ...parent,
        right: parent.left + parent.width,
        bottom: parent.top + parent.height,
        x: parent.left,
        y: parent.top,
        toJSON: () => parent,
      } as DOMRect;
    }
    return {
      left: 0,
      top: 0,
      width: 0,
      height: 0,
      right: 0,
      bottom: 0,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect;
  });
}

/** jsdom has no layout: build the box a browser would report. */
function box(left: number, top: number, width: number, height: number): DOMRect {
  return {
    left,
    top,
    width,
    height,
    right: left + width,
    bottom: top + height,
    x: left,
    y: top,
    toJSON: () => ({}),
  } as DOMRect;
}

/**
 * jsdom has no layout, so the sheet's inline `bottom`/`max-height` are turned
 * back into the boxes a browser would give it and its header.
 */
function stubPhoneLayout({
  viewportTop,
  viewportHeight,
  composer,
}: {
  viewportTop: number;
  viewportHeight: number;
  composer: { top: number; height: number };
}): void {
  vi.stubGlobal("visualViewport", {
    height: viewportHeight,
    offsetTop: viewportTop,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
  vi.spyOn(HTMLElement.prototype, "offsetParent", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.classList.contains("q-ph-sheet") ? document.body : null;
  });
  const composerBox = box(0, composer.top, 390, composer.height);
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this === document.body) return composerBox;
    const element = this as HTMLElement;
    const sheet = element.classList.contains("q-ph-sheet")
      ? element
      : element.closest<HTMLElement>(".q-ph-sheet");
    if (!sheet) return box(0, 0, 0, 0);
    const bottom = composerBox.bottom - (Number.parseFloat(sheet.style.bottom) || 0);
    const height = Number.parseFloat(sheet.style.maxHeight) || 0;
    const top = bottom - height;
    if (element === sheet) return box(0, top, 390, height);
    // Done sits in the sheet's fixed header, 8 px below its top edge.
    return box(16, top + 8, 60, 22);
  });
}

function renderMenu(
  anchor: { left: number; bottom: number },
  overrides: {
    isPhone?: boolean;
    indexedCount?: number;
    truncated?: boolean;
    rows?: ComposerMenuRow[];
    query?: string;
    lineHeight?: number;
    kind?: "file" | "pr";
    workspaceName?: string;
  } = {},
) {
  const view = render(
    <ComposerMenu
      kind={overrides.kind ?? "file"}
      rows={overrides.rows ?? rows}
      activeIndex={0}
      anchor={anchor}
      {...(overrides.lineHeight === undefined ? {} : { lineHeight: overrides.lineHeight })}
      loading={false}
      error={null}
      workspaceName={overrides.workspaceName ?? "repo"}
      query={overrides.query ?? ""}
      isPhone={overrides.isPhone ?? false}
      indexedCount={overrides.indexedCount ?? rows.length}
      truncated={overrides.truncated ?? false}
      listId="menu"
      onSelect={() => undefined}
      onHighlight={() => undefined}
      onClose={() => undefined}
    />,
  );
  const menu = view.container.querySelector<HTMLElement>(".q-comp-menu, .q-comp-sheet");
  if (!menu) throw new Error("The popover did not render.");
  return { view, menu };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("ComposerMenu placement wiring", () => {
  it("applies the measured, right-clamped position", async () => {
    vi.spyOn(window, "innerWidth", "get").mockReturnValue(1_200);
    vi.spyOn(window, "innerHeight", "get").mockReturnValue(800);
    stubLayout({
      width: 420,
      height: 320,
      parent: { left: 0, top: 600, width: 500, height: 96 },
    });

    const { menu } = renderMenu({ left: 900, bottom: 80 });

    await waitFor(() => expect(menu.style.left).toBe("772px"));
    // Geometry, not a test-only attribute: the popover hangs above the
    // composer's bottom edge and has no top offset.
    expect(menu.style.bottom).toBe("80px");
    expect(menu.style.top).toBe("");
    expect(screen.getByRole("listbox", { name: "Mention" })).toBeTruthy();
  });

  it("flips below the caret when the measured height does not fit above", async () => {
    vi.spyOn(window, "innerWidth", "get").mockReturnValue(1_200);
    vi.spyOn(window, "innerHeight", "get").mockReturnValue(800);
    stubLayout({
      width: 300,
      height: 320,
      parent: { left: 0, top: 0, width: 500, height: 96 },
    });

    const { menu } = renderMenu({ left: 100, bottom: 80 });

    await waitFor(() => expect(menu.style.top).toBe("47px"));
    // Flipped means it was placed from the top edge instead: below the caret
    // line (22 px) plus the 21 px line height and a 4 px gap.
    expect(Number.parseFloat(menu.style.top)).toBeGreaterThan(22);
    expect(menu.style.bottom).toBe("");
    expect(menu.style.left).toBe("100px");
  });

  it("places the flip-below top using the measured line height", async () => {
    vi.spyOn(window, "innerWidth", "get").mockReturnValue(1_200);
    vi.spyOn(window, "innerHeight", "get").mockReturnValue(800);
    stubLayout({
      width: 300,
      height: 320,
      parent: { left: 0, top: 0, width: 500, height: 96 },
    });

    // The caret line is 40 px tall, not the 21 px default.
    const { menu } = renderMenu({ left: 100, bottom: 80 }, { lineHeight: 40 });

    await waitFor(() => expect(menu.style.top).toBe("66px"));
  });
});

describe("ComposerMenu partial index note", () => {
  it("keeps the note outside the scrolling list so it stays visible", () => {
    const { menu } = renderMenu(
      { left: 0, bottom: 80 },
      { indexedCount: 5, truncated: true, query: "nothing-matches", rows: [] },
    );

    const list = within(menu).getByRole("listbox");
    const note = within(menu).getByText("Showing the first 5 files.");
    expect(list.contains(note)).toBe(false);
    expect(menu.contains(note)).toBe(true);
    expect(within(menu).getByText("No files match “nothing-matches”.")).toBeTruthy();
  });
});

describe("ComposerMenu phone sheet height", () => {
  it("keeps the sheet and Done on screen when the composer sits below the keyboard", async () => {
    stubPhoneLayout({ viewportTop: 0, viewportHeight: 540, composer: { top: 700, height: 96 } });

    const { menu } = renderMenu(
      { left: 0, bottom: 0 },
      { isPhone: true, indexedCount: 5, truncated: true },
    );

    // The visible viewport ends at 540, not at the composer's top: the sheet's
    // bottom edge stops 8 px above the keyboard (796 - 532 = 264 px from its
    // container's bottom).
    await waitFor(() => expect(menu.style.bottom).toBe("264px"));
    expect(menu.style.maxHeight).toBe("524px");

    const sheet = menu.getBoundingClientRect();
    expect(sheet.bottom).toBe(532);
    expect(sheet.top).toBe(8);
    const done = within(menu).getByRole("button", { name: "Done" }).getBoundingClientRect();
    expect(done.top).toBeGreaterThanOrEqual(0);
    expect(done.bottom).toBeLessThanOrEqual(540);

    const list = within(menu).getByRole("listbox");
    expect(list.contains(within(menu).getByText("Showing the first 5 files."))).toBe(false);
  });

  it("covers the composer when only 9 px is left above it", async () => {
    stubPhoneLayout({ viewportTop: 0, viewportHeight: 540, composer: { top: 9, height: 96 } });

    const { menu } = renderMenu({ left: 0, bottom: 0 }, { isPhone: true });

    // No room for the header and a row, so the sheet spans the visible
    // viewport instead of collapsing to zero height: 105 - 540 = -435.
    await waitFor(() => expect(menu.style.bottom).toBe("-435px"));
    expect(menu.style.maxHeight).toBe("540px");

    // Covering the composer means the sheet span is exactly the visible
    // viewport; its height and both edges are the geometry that matters.
    const sheet = menu.getBoundingClientRect();
    expect(sheet.top).toBe(0);
    expect(sheet.bottom).toBe(540);
    expect(sheet.height).toBe(540);
    expect(within(menu).getByRole("listbox").getBoundingClientRect().top).toBeGreaterThanOrEqual(
      sheet.top,
    );
    const done = within(menu).getByRole("button", { name: "Done" }).getBoundingClientRect();
    expect(done.top).toBeGreaterThanOrEqual(0);
    expect(done.bottom).toBeLessThanOrEqual(540);
    expect(screen.getByRole("listbox", { name: "Mention" })).toBeTruthy();
  });

  it("names no folder when the draft has none (a chat)", () => {
    renderMenu({ left: 0, bottom: 0 }, { rows: [], workspaceName: "" });
    expect(
      screen.getByText("This chat has no project folder, so there are no files to mention."),
    ).toBeTruthy();
    cleanup();
    renderMenu({ left: 0, bottom: 0 }, { rows: [], kind: "pr", workspaceName: "" });
    expect(
      screen.getByText(
        "This chat has no project folder, so there are no pull requests to mention.",
      ),
    ).toBeTruthy();
    cleanup();
    renderMenu({ left: 0, bottom: 0 }, { rows: [], isPhone: true, workspaceName: "" });
    expect(screen.queryByText(/Files in/)).toBeNull();
  });
});

describe("ComposerMenu groups", () => {
  it("puts each group's options in a group named by its heading", () => {
    const grouped: ComposerMenuRow[] = [
      { kind: "command", id: "stop", label: "Stop the turn", icon: "stop", group: "rein" },
      { kind: "command", id: "terminal", label: "Terminal", icon: "terminal", group: "rein" },
      { kind: "entity", id: "compact", entity: "slash", label: "/compact", group: "Claude Code" },
    ];
    renderMenu({ left: 0, bottom: 0 }, { rows: grouped });
    const listbox = screen.getByRole("listbox");
    const groups = within(listbox).getAllByRole("group");
    expect(groups).toHaveLength(2);
    const rein = within(listbox).getByRole("group", { name: "rein" });
    expect(
      within(rein)
        .getAllByRole("option")
        .map((option) => option.id),
    ).toEqual(["menu-option-0", "menu-option-1"]);
    const claude = within(listbox).getByRole("group", { name: "Claude Code" });
    expect(
      within(claude)
        .getAllByRole("option")
        .map((option) => option.id),
    ).toEqual(["menu-option-2"]);
    // Every child of the listbox is an option or a group: no bare headings.
    for (const child of Array.from(listbox.children)) {
      const role = child.getAttribute("role") ?? (child.tagName === "FIELDSET" ? "group" : null);
      expect(["option", "group"]).toContain(role);
    }
  });
});

it("says that the pointer is on the row that is highlighted already", () => {
  const onHighlight = vi.fn();
  render(
    <ComposerMenu
      kind="file"
      rows={[{ kind: "file", id: "a.ts", path: "a.ts" }]}
      activeIndex={0}
      anchor={{ left: 0, bottom: 0 }}
      loading
      error={null}
      workspaceName="code"
      query="a"
      isPhone={false}
      indexedCount={1}
      truncated={false}
      listId="menu"
      onSelect={() => undefined}
      onHighlight={onHighlight}
      onClose={() => undefined}
    />,
  );
  const row = screen.getByRole("option");
  fireEvent.mouseMove(row, { screenX: 40, screenY: 90 });
  expect(onHighlight).not.toHaveBeenCalled();
  fireEvent.mouseMove(row, { screenX: 41, screenY: 90 });
  expect(onHighlight).toHaveBeenCalledWith(0);
});

/** The menu with the highlight held as the composer holds it. */
function SteppedMenu({ rows, query = "" }: { rows: ComposerMenuRow[]; query?: string }) {
  const [active, setActive] = useState(0);
  return (
    <>
      <button type="button" onClick={() => setActive((at) => at + 1)}>
        down
      </button>
      <ComposerMenu
        kind="command"
        rows={rows}
        activeIndex={active}
        anchor={{ left: 0, bottom: 0 }}
        loading={false}
        error={null}
        workspaceName="code"
        query={query}
        isPhone={false}
        indexedCount={0}
        truncated={false}
        listId="menu"
        onSelect={() => undefined}
        onHighlight={setActive}
        onClose={() => undefined}
      />
    </>
  );
}

describe("a long list and a resting pointer", () => {
  /** Labels read since the last reset: one per row drawn. */
  let drawn = 0;
  const skills = (count: number): ComposerMenuRow[] =>
    Array.from({ length: count }, (_, index) => ({
      kind: "entity",
      entity: "skill",
      id: `skill:${index}`,
      get label() {
        drawn += 1;
        return `/skill-${index}`;
      },
    }));

  const options = () => screen.getAllByRole("option");
  const selected = () => options().findIndex((row) => row.getAttribute("aria-selected") === "true");
  const down = () => fireEvent.click(screen.getByRole("button", { name: "down" }));

  it("draws two rows again for one move of the highlight", () => {
    render(<SteppedMenu rows={skills(40)} />);
    drawn = 0;
    down();
    expect(selected()).toBe(1);
    expect(drawn).toBe(2);
  });

  it("draws a page of rows, and more as the highlight or the scroll gets there", () => {
    render(<SteppedMenu rows={skills(500)} />);
    expect(options()).toHaveLength(MENU_PAGE);
    expect(options()[3]?.getAttribute("aria-setsize")).toBe("500");
    expect(options()[3]?.getAttribute("aria-posinset")).toBe("4");
    for (let step = 0; step < MENU_PAGE; step += 1) down();
    expect(selected()).toBe(MENU_PAGE);
    expect(options()).toHaveLength(MENU_PAGE * 2);

    const list = screen.getByRole("listbox");
    Object.defineProperty(list, "scrollHeight", { value: 3_200, configurable: true });
    Object.defineProperty(list, "clientHeight", { value: 264, configurable: true });
    list.scrollTop = 500;
    fireEvent.scroll(list);
    expect(options()).toHaveLength(MENU_PAGE * 2);
    list.scrollTop = 2_900;
    fireEvent.scroll(list);
    expect(options()).toHaveLength(MENU_PAGE * 3);
  });

  it("picks a row for a pointer that moves, not for one the list opened under", () => {
    render(<SteppedMenu rows={skills(5)} />);
    const row = options()[3] as HTMLElement;
    // What a browser sends when a row appears or scrolls under a still pointer.
    fireEvent.mouseEnter(row);
    fireEvent.mouseOver(row);
    fireEvent.mouseMove(row, { screenX: 40, screenY: 90 });
    fireEvent.mouseMove(options()[2] as HTMLElement, { screenX: 40, screenY: 90 });
    expect(selected()).toBe(0);
    fireEvent.mouseMove(row, { screenX: 42, screenY: 90 });
    expect(selected()).toBe(3);
  });

  it("scrolls to a highlight the keyboard moved, or a new query, not the pointer's", () => {
    const original = Element.prototype.scrollIntoView;
    const scrolled = vi.fn();
    Element.prototype.scrollIntoView = scrolled;
    try {
      const rows = skills(5);
      const view = render(<SteppedMenu rows={rows} />);
      scrolled.mockClear();
      // Onto the row: a hand moves through more than one place.
      fireEvent.mouseMove(options()[2] as HTMLElement, { screenX: 40, screenY: 80 });
      fireEvent.mouseMove(options()[3] as HTMLElement, { screenX: 40, screenY: 96 });
      expect(selected()).toBe(3);
      expect(scrolled).not.toHaveBeenCalled();
      down();
      expect(scrolled).toHaveBeenCalledTimes(1);
      view.rerender(<SteppedMenu rows={rows} query="sk" />);
      expect(scrolled).toHaveBeenCalledTimes(2);
    } finally {
      Element.prototype.scrollIntoView = original;
    }
  });
});
