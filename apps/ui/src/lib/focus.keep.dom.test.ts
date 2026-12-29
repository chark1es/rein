// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { keepFocus } from "./focus";

let stop: () => void;
beforeEach(() => {
  stop = keepFocus();
});
afterEach(() => {
  stop();
  document.body.innerHTML = "";
});

/** Lets the observer and the frame it waits for run. */
const settle = async () => {
  await Promise.resolve();
  await new Promise((resolve) => requestAnimationFrame(() => setTimeout(resolve)));
};
const get = <T extends HTMLElement = HTMLButtonElement>(id: string) =>
  document.getElementById(id) as T;
const key = (type: "keydown" | "keyup", el: Element, name = "Enter") =>
  el.dispatchEvent(new KeyboardEvent(type, { key: name, bubbles: true }));
/** Presses a focused control with the keyboard. */
const press = (el: HTMLElement) => {
  key("keydown", el);
  el.click();
  key("keyup", el);
};
/** What Chromium does with a focused control that was disabled. */
const drop = () => (document.activeElement as HTMLElement | null)?.blur();

describe("keepFocus", () => {
  it("gives a busy button the focus back once it works again", async () => {
    document.body.innerHTML = `<main><button type="button" id="save">Save</button><button type="button" id="b">B</button></main>`;
    const save = get("save");
    save.focus();
    press(save);
    save.disabled = true;
    drop();
    await settle();
    expect(document.activeElement).toBe(document.body);
    save.disabled = false;
    await settle();
    expect(document.activeElement).toBe(save);
  });

  it("lets the dialog hold it meanwhile, so Escape still reaches it", async () => {
    document.body.innerHTML = `<div role="dialog" id="d"><button type="button" id="save">Save</button></div>`;
    const save = get("save");
    save.focus();
    press(save);
    save.disabled = true;
    drop();
    await settle();
    expect(document.activeElement).toBe(get("d"));
    save.disabled = false;
    await settle();
    expect(document.activeElement).toBe(save);
  });

  it("never takes focus the person moved while the button was busy", async () => {
    document.body.innerHTML = `<main><button type="button" id="save">Save</button><input id="field"></main>`;
    const save = get("save");
    save.focus();
    press(save);
    save.disabled = true;
    drop();
    await settle();
    get("field").focus();
    save.disabled = false;
    await settle();
    expect(document.activeElement).toBe(get("field"));
  });

  it("leaves it be after a press on empty page", async () => {
    document.body.innerHTML = `<main><button type="button" id="save">Save</button><p id="p">text</p></main>`;
    const save = get("save");
    save.focus();
    save.disabled = true;
    drop();
    await settle();
    get("p").dispatchEvent(new Event("pointerdown", { bubbles: true }));
    save.disabled = false;
    await settle();
    expect(document.activeElement).toBe(document.body);
  });

  it("moves to what took the place of a control the person used", async () => {
    document.body.innerHTML = `<main><button type="button" id="first">A</button><form id="edit"><input id="title"><button type="button" id="cancel">Cancel</button></form><button type="button" id="next">C</button></main>`;
    const cancel = get("cancel");
    cancel.focus();
    press(cancel);
    const edit = document.createElement("button");
    edit.textContent = "Edit title";
    get("edit").replaceWith(edit);
    await settle();
    expect(document.activeElement).toBe(edit);
  });

  it("skips fields, and falls back to the dialog", async () => {
    document.body.innerHTML = `<div role="dialog" id="d"><input id="field"><button type="button" id="gone">Remove</button></div>`;
    const gone = get("gone");
    gone.focus();
    press(gone);
    gone.remove();
    await settle();
    expect(document.activeElement).toBe(get("d"));
  });

  it("does nothing for a screen that changed by itself", async () => {
    document.body.innerHTML = `<main><button type="button" id="a">A</button><button type="button" id="b">B</button></main>`;
    get("a").focus();
    get("a").remove();
    await settle();
    expect(document.activeElement).toBe(document.body);
  });

  it("does not leave the panel that went away for another", async () => {
    document.body.innerHTML = `<main><button type="button" id="a">A</button></main><aside id="panel"><button type="button" id="close">Close</button></aside>`;
    const close = get("close");
    close.focus();
    press(close);
    get("panel").remove();
    await settle();
    expect(document.activeElement).toBe(document.body);
  });

  it("waits for a held key, so its repeat presses nothing else", async () => {
    document.body.innerHTML = `<main><button type="button" id="dismiss">Dismiss</button><button type="button" id="delete">Delete</button></main>`;
    const dismiss = get("dismiss");
    dismiss.focus();
    key("keydown", dismiss);
    dismiss.click();
    dismiss.remove();
    await settle();
    expect(document.activeElement).toBe(document.body);
    key("keyup", document.body);
    expect(document.activeElement).toBe(get("delete"));
  });

  it("leaves focus the screen's own code placed", async () => {
    document.body.innerHTML = `<main><button type="button" id="a">A</button><button type="button" id="b">B</button><button type="button" id="c">C</button></main>`;
    const a = get("a");
    a.focus();
    press(a);
    a.remove();
    get("c").focus();
    await settle();
    expect(document.activeElement).toBe(get("c"));
  });
});
