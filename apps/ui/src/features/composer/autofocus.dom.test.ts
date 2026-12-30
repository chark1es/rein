// @vitest-environment jsdom
import { fireEvent } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { focusIfNowhere, focusOnOpen, giveFocusBack, PERSON_MS, typeInto } from "./autofocus";

let clock = 1_000_000;
let frames: FrameRequestCallback[] = [];
let undo: Array<() => void> = [];

function box(): HTMLTextAreaElement {
  return document.querySelector("#box") as HTMLTextAreaElement;
}

/** The main pointer: `fine` on a desktop, `coarse` on a phone or tablet. */
function pointer(kind: "fine" | "coarse") {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === `(pointer: ${kind})` }));
}

function runFrames() {
  const due = frames;
  frames = [];
  for (const frame of due) frame(0);
}

const find = (selector: string) => document.querySelector(selector) as HTMLElement;

/** A press on `selector` that leaves it focused, as Chromium does. */
function click(selector: string) {
  const element = find(selector);
  fireEvent.pointerDown(element);
  element.focus();
  fireEvent.click(element);
}

beforeEach(() => {
  // Each test starts long after what the one before pressed.
  clock += 60_000;
  frames = [];
  undo = [];
  vi.spyOn(performance, "now").mockImplementation(() => clock);
  vi.stubGlobal("requestAnimationFrame", (frame: FrameRequestCallback) => frames.push(frame));
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    frames[id - 1] = () => undefined;
  });
  pointer("fine");
  document.body.innerHTML = `
    <nav><div role="option" tabindex="0" id="row"></div></nav>
    <main>
      <button id="tool"></button>
      <div class="terminal-surface"><div tabindex="0" id="shell"></div></div>
      <section class="q-ask"><button id="allow"></button></section>
      <textarea id="box">a draft</textarea>
    </main>
    <input id="search" />`;
});

afterEach(() => {
  for (const stop of undo) stop();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

describe("a thread that opens", () => {
  const open = (options?: { beside?: boolean }) => undo.push(focusOnOpen(box, options));

  it("puts the caret after the draft when a person opened it", () => {
    click("#row");
    open();
    expect(document.activeElement).toBe(box());
    expect(box().selectionStart).toBe("a draft".length);
  });

  it("counts Enter on its row, which arrow keys alone never reach", () => {
    find("#row").focus();
    fireEvent.keyDown(find("#row"), { key: "Enter" });
    open();
    expect(document.activeElement).toBe(box());
  });

  it("leaves focus alone when nobody opened it, and on a touch device", () => {
    open();
    expect(document.activeElement).toBe(document.body);
    click("#row");
    clock += PERSON_MS + 1;
    open();
    expect(document.activeElement).toBe(find("#row"));
    pointer("coarse");
    click("#row");
    open();
    expect(document.activeElement).toBe(find("#row"));
  });

  it.each(["#search", "#shell", "#allow"])("never takes it from %s", (selector) => {
    click(selector);
    open();
    expect(document.activeElement).toBe(find(selector));
  });

  it("waits for the palette it was picked in, unless the person went on", () => {
    document.body.insertAdjacentHTML("beforeend", '<div role="dialog" aria-modal="true"></div>');
    fireEvent.keyDown(document.body, { key: "Enter" });
    open();
    expect(document.activeElement).toBe(document.body);
    find('[role="dialog"]').remove();
    runFrames();
    expect(document.activeElement).toBe(box());

    box().blur();
    document.body.insertAdjacentHTML("beforeend", '<div role="dialog" aria-modal="true"></div>');
    fireEvent.keyDown(document.body, { key: "Enter" });
    open();
    find('[role="dialog"]').remove();
    clock += 10;
    fireEvent.pointerDown(find("#tool"));
    runFrames();
    expect(document.activeElement).toBe(document.body);
  });

  it("gives way beside the thread to its box, and to a tab reached with the keys", () => {
    click("#row");
    open({ beside: true });
    find("#search").focus();
    runFrames();
    expect(document.activeElement).toBe(find("#search"));

    fireEvent.keyDown(find("#search"), { key: "Tab" });
    find("#tool").focus();
    open({ beside: true });
    runFrames();
    expect(document.activeElement).toBe(find("#tool"));

    click("#tool");
    open({ beside: true });
    runFrames();
    expect(document.activeElement).toBe(box());
  });
});

describe("typing with the focus nowhere", () => {
  const press = (init: KeyboardEventInit & { keyCode?: number }) =>
    fireEvent.keyDown(document.activeElement ?? document.body, init);

  beforeEach(() => {
    undo.push(typeInto(box));
  });

  it("goes to the message box, before the character lands", () => {
    // Not taken: the browser writes the character where the focus is now.
    expect(press({ key: "h" })).toBe(true);
    expect(document.activeElement).toBe(box());
    expect(box().selectionStart).toBe("a draft".length);
  });

  it("goes there from a button in the thread that was clicked, not one reached by Tab", () => {
    click("#tool");
    press({ key: "h" });
    expect(document.activeElement).toBe(box());
    press({ key: "Tab" });
    find("#tool").focus();
    press({ key: "h" });
    expect(document.activeElement).toBe(find("#tool"));
  });

  it.each(["#search", "#shell", "#allow", "#row"])("stays in %s", (selector) => {
    click(selector);
    press({ key: "h" });
    expect(document.activeElement).toBe(find(selector));
  });

  it.each([
    ["a shortcut", { key: "k", metaKey: true }],
    ["Space, which scrolls", { key: " " }],
    ["a key with no character", { key: "ArrowDown" }],
    ["an input method's key", { key: "h", isComposing: true }],
    ["Safari's input method key", { key: "h", keyCode: 229 }],
  ])("leaves %s alone", (_name, init) => {
    press(init);
    expect(document.activeElement).toBe(document.body);
  });

  it("stays out of an open dialog or menu, and off a touch device", () => {
    document.body.insertAdjacentHTML("beforeend", '<div role="menu" data-open></div>');
    press({ key: "h" });
    expect(document.activeElement).toBe(document.body);
    find('[role="menu"]').remove();
    pointer("coarse");
    press({ key: "h" });
    expect(document.activeElement).toBe(document.body);
  });
});

it("takes back a focus that went with what held it, and no other", () => {
  focusIfNowhere(box());
  expect(document.activeElement).toBe(box());
  find("#search").focus();
  focusIfNowhere(box());
  expect(document.activeElement).toBe(find("#search"));
});

describe("an approval that arrives", () => {
  const open = (options?: { beside?: boolean }) => undo.push(focusOnOpen(box, options));

  it("gets the keyboard back from a box only rein put the caret in", () => {
    click("#row");
    open();
    expect(document.activeElement).toBe(box());
    giveFocusBack();
    expect(document.activeElement).toBe(document.body);
  });

  it.each<[string, () => void]>([
    ["typed", () => fireEvent.keyDown(box(), { key: "a" })],
    ["clicked into it", () => click("#box")],
    [
      "wrote something without a key",
      () => {
        box().value = "a draft, dictated";
      },
    ],
  ])("leaves the caret with somebody who %s", (_, act) => {
    click("#row");
    open();
    clock += 1;
    act();
    giveFocusBack();
    expect(document.activeElement).toBe(box());
  });

  it("leaves a focus that was never rein's own", () => {
    click("#box");
    giveFocusBack();
    expect(document.activeElement).toBe(box());
  });

  it("keeps the caret out of the box when its card is there first", () => {
    find(".q-ask").setAttribute("data-approval-answerable", "ap");
    click("#row");
    open();
    expect(document.activeElement).not.toBe(box());
  });
});
