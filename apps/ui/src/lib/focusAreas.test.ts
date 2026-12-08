// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";

import { currentArea, cycleFocus, moveRowFocus } from "./focusAreas";

/** A window with every area on screen, the second sidebar row selected. */
function layout(options: { panel?: boolean; composer?: boolean } = {}) {
  const { panel = true, composer = true } = options;
  document.body.innerHTML = `
    <nav class="q-side">
      <div role="option" tabindex="-1" data-thread-id="t1" aria-selected="false">One</div>
      <div role="option" tabindex="0" data-thread-id="t2" aria-selected="true">Two</div>
      <div role="option" tabindex="-1" data-thread-id="t3" aria-selected="false">Three</div>
    </nav>
    <main>
      <div class="q-stream"><p>Transcript</p></div>
      ${composer ? '<div class="q-dock"><textarea aria-label="composer"></textarea></div>' : ""}
    </main>
    ${
      panel
        ? `<aside class="q-rp">
            <button role="tab" aria-selected="false">Changes</button>
            <button role="tab" aria-selected="true">Files</button>
          </aside>`
        : ""
    }
  `;
}

const el = (selector: string) => document.querySelector<HTMLElement>(selector) as HTMLElement;

afterEach(() => {
  document.body.innerHTML = "";
});

describe("cycleFocus", () => {
  it("goes sidebar → conversation → composer → panel and wraps", () => {
    layout();
    el('[data-thread-id="t1"]').focus();
    const visited: (string | null)[] = [];
    for (let press = 0; press < 4; press += 1) {
      expect(cycleFocus(1)).toBe(true);
      visited.push(currentArea());
    }
    expect(visited).toEqual(["conversation", "composer", "panel", "sidebar"]);
  });

  it("lands on each area's own target: the selected row, the transcript, the field, the open tab", () => {
    layout();
    el(".q-dock textarea").focus();
    cycleFocus(1);
    expect(document.activeElement?.textContent).toBe("Files");
    cycleFocus(1);
    expect(document.activeElement?.getAttribute("data-thread-id")).toBe("t2");
    cycleFocus(1);
    expect(document.activeElement).toBe(el(".q-stream"));
  });

  it("goes the other way with -1", () => {
    layout();
    el('[data-thread-id="t2"]').focus();
    const visited: (string | null)[] = [];
    for (let press = 0; press < 4; press += 1) {
      cycleFocus(-1);
      visited.push(currentArea());
    }
    expect(visited).toEqual(["panel", "composer", "conversation", "sidebar"]);
  });

  it("starts at the first area going forward, and the last going back, from outside any area", () => {
    layout();
    expect(cycleFocus(1)).toBe(true);
    expect(currentArea()).toBe("sidebar");
    (document.activeElement as HTMLElement).blur();
    expect(cycleFocus(-1)).toBe(true);
    expect(currentArea()).toBe("panel");
  });

  it("skips areas that are not on screen", () => {
    layout({ panel: false, composer: false });
    el(".q-stream").setAttribute("tabindex", "-1");
    el(".q-stream").focus();
    expect(cycleFocus(1)).toBe(true);
    expect(currentArea()).toBe("sidebar");
  });

  it("stays put while a dialog is open", () => {
    layout();
    const dialog = document.createElement("div");
    dialog.setAttribute("aria-modal", "true");
    document.body.append(dialog);
    const row = el('[data-thread-id="t1"]');
    row.focus();
    expect(cycleFocus(1)).toBe(false);
    expect(cycleFocus(-1)).toBe(false);
    expect(document.activeElement).toBe(row);
  });
});

describe("moveRowFocus", () => {
  const focused = () => document.activeElement?.getAttribute("data-thread-id");

  it("moves up and down one row without leaving the ends", () => {
    layout();
    const middle = el('[data-thread-id="t2"]');
    middle.focus();
    expect(moveRowFocus(middle, "ArrowDown")).toBe(true);
    expect(focused()).toBe("t3");
    expect(moveRowFocus(el('[data-thread-id="t3"]'), "ArrowDown")).toBe(false);
    expect(focused()).toBe("t3");
    expect(moveRowFocus(el('[data-thread-id="t3"]'), "ArrowUp")).toBe(true);
    expect(focused()).toBe("t2");
    expect(moveRowFocus(el('[data-thread-id="t1"]'), "ArrowUp")).toBe(false);
  });

  it("jumps to the first and last row with Home and End", () => {
    layout();
    const middle = el('[data-thread-id="t2"]');
    expect(moveRowFocus(middle, "End")).toBe(true);
    expect(focused()).toBe("t3");
    expect(moveRowFocus(el('[data-thread-id="t3"]'), "Home")).toBe(true);
    expect(focused()).toBe("t1");
    // Already there: nothing to move.
    expect(moveRowFocus(el('[data-thread-id="t1"]'), "Home")).toBe(false);
  });

  it("leaves every other key alone, and anything that is not a row", () => {
    layout();
    const middle = el('[data-thread-id="t2"]');
    middle.focus();
    expect(moveRowFocus(middle, "ArrowLeft")).toBe(false);
    expect(moveRowFocus(middle, "Enter")).toBe(false);
    expect(moveRowFocus(el(".q-stream"), "ArrowDown")).toBe(false);
    expect(focused()).toBe("t2");
  });

  it("keeps to the row's own list", () => {
    layout();
    const other = document.createElement("div");
    other.setAttribute("data-row-list", "");
    other.innerHTML = '<div role="option" tabindex="-1" data-thread-id="x1">Elsewhere</div>';
    document.body.append(other);
    expect(moveRowFocus(el('[data-thread-id="t3"]'), "ArrowDown")).toBe(false);
    expect(moveRowFocus(el('[data-thread-id="x1"]'), "ArrowUp")).toBe(false);
  });
});
