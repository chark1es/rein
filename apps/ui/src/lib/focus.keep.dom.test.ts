// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { keepFocus } from "./focus";

let stop: () => void;
beforeEach(() => {
  stop = keepFocus();
});
afterEach(() => {
  stop();
  document.body.innerHTML = "";
});

/** Lets the observer and the two frames a hand-over can take run. */
const settle = async () => {
  await Promise.resolve();
  for (let frame = 0; frame < 3; frame++) {
    await new Promise((resolve) => requestAnimationFrame(() => setTimeout(resolve)));
  }
};
const get = <T extends HTMLElement = HTMLButtonElement>(id: string) =>
  document.getElementById(id) as T;
const key = (
  type: "keydown" | "keyup",
  el: Element,
  name = "Enter",
  init: KeyboardEventInit = {},
) => el.dispatchEvent(new KeyboardEvent(type, { key: name, code: name, bubbles: true, ...init }));
/** Presses a focused control with the keyboard. */
const press = (el: HTMLElement) => {
  key("keydown", el);
  el.click();
  key("keyup", el);
};
/** Disables a focused control as Chromium does: the focus falls to the page. */
const busy = (el: HTMLButtonElement | HTMLInputElement) => {
  el.disabled = true;
  el.blur();
};

describe("keepFocus never puts the focus on a button", () => {
  it("holds a busy button's place, and leaves it there once it works again", async () => {
    document.body.innerHTML = `<div role="dialog"><div id="foot"><button type="button" id="cancel">Cancel</button><button type="button" id="save">Save</button></div></div>`;
    const save = get("save");
    save.focus();
    press(save);
    busy(save);
    await settle();
    // In the dialog, so Escape reaches it; on nothing Enter could press.
    expect(document.activeElement).toBe(get("foot"));
    save.disabled = false;
    await settle();
    expect(document.activeElement).toBe(get("foot"));
  });

  it("does not follow a button that now approves another request", async () => {
    document.body.innerHTML = `<main><section id="card"><p id="what">rm -rf build</p><button type="button" id="approve">Approve</button></section></main>`;
    const approve = get("approve");
    approve.focus();
    press(approve);
    busy(approve);
    await settle();
    // One element, reused for the next request in the queue.
    get("what").textContent = "git push --force";
    approve.disabled = false;
    await settle();
    expect(document.activeElement).not.toBe(approve);
  });

  it("holds the place of a control that went, not the one that took its turn", async () => {
    document.body.innerHTML = `<main><ul><li id="row"><button type="button" id="dismiss">Dismiss</button><button type="button" id="delete">Delete</button></li></ul></main>`;
    const dismiss = get("dismiss");
    dismiss.focus();
    press(dismiss);
    dismiss.remove();
    await settle();
    expect(document.activeElement).toBe(get("row"));
  });

  it("steps out of a row that Enter opens", async () => {
    document.body.innerHTML = `<main id="page"><div role="button" tabindex="0" id="row"><span><button type="button" id="pin">Unpin</button></span></div></main>`;
    const pin = get("pin");
    pin.focus();
    press(pin);
    pin.remove();
    await settle();
    expect(document.activeElement).toBe(get("page"));
  });

  it("leaves no trace on the place once the focus moves on", async () => {
    document.body.innerHTML = `<main><p id="place"><button type="button" id="gone">Dismiss</button></p><input id="field"></main>`;
    const gone = get("gone");
    gone.focus();
    press(gone);
    gone.remove();
    await settle();
    expect(document.activeElement).toBe(get("place"));
    get("field").focus();
    expect(get("place").hasAttribute("tabindex")).toBe(false);
  });
});

describe("keepFocus and what the person was filling in", () => {
  it("gives a field the focus back once it works again", async () => {
    document.body.innerHTML = `<main><p><input id="name" aria-label="Name"></p></main>`;
    const name = get<HTMLInputElement>("name");
    name.focus();
    busy(name);
    await settle();
    name.disabled = false;
    await settle();
    expect(document.activeElement).toBe(name);
  });

  it("does not, when the element is another field by then", async () => {
    document.body.innerHTML = `<main><p><input id="answer" aria-label="Answer to: Which color?"></p></main>`;
    const answer = get<HTMLInputElement>("answer");
    answer.focus();
    busy(answer);
    await settle();
    answer.setAttribute("aria-label", "Answer to: Delete the branch?");
    answer.disabled = false;
    await settle();
    expect(document.activeElement).not.toBe(answer);
  });

  it("waits for a held key itself, whatever other key is tapped meanwhile", async () => {
    document.body.innerHTML = `<main><p><button type="button" role="switch" id="toggle" aria-label="Sync"></button></p></main>`;
    const toggle = get("toggle");
    toggle.focus();
    key("keydown", toggle);
    busy(toggle);
    await settle();
    toggle.disabled = false;
    key("keydown", document.body, "Shift");
    key("keyup", document.body, "Shift");
    await settle();
    expect(document.activeElement).not.toBe(toggle);
    key("keyup", document.body);
    await settle();
    expect(document.activeElement).toBe(toggle);
  });

  it("follows Enter and Space each on its own", async () => {
    document.body.innerHTML = `<main><p><button type="button" role="switch" id="toggle" aria-label="Sync"></button></p></main>`;
    const toggle = get("toggle");
    toggle.focus();
    key("keydown", toggle, "Enter");
    key("keydown", toggle, " ", { code: "Space" });
    busy(toggle);
    await settle();
    toggle.disabled = false;
    key("keyup", document.body, "Enter");
    await settle();
    expect(document.activeElement).not.toBe(toggle);
    key("keyup", document.body, " ", { code: "Space" });
    await settle();
    expect(document.activeElement).toBe(toggle);
  });

  it("is not stuck by Cmd+Enter, whose release macOS never reports", async () => {
    document.body.innerHTML = `<main><p><input id="name" aria-label="Name"></p></main>`;
    const name = get<HTMLInputElement>("name");
    name.focus();
    key("keydown", name, "Enter", { metaKey: true });
    key("keyup", name, "Meta");
    busy(name);
    await settle();
    name.disabled = false;
    await settle();
    expect(document.activeElement).toBe(name);
  });

  it("raises no phone's keyboard again", async () => {
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    document.body.innerHTML = `<main><p><input id="name" aria-label="Name"></p></main>`;
    const name = get<HTMLInputElement>("name");
    name.focus();
    busy(name);
    await settle();
    name.disabled = false;
    await settle();
    expect(document.activeElement).not.toBe(name);
    vi.unstubAllGlobals();
  });
});

describe("keepFocus and what the person did since", () => {
  const form = () => {
    document.body.innerHTML = `<main><p><input id="name" aria-label="Name"></p><input id="other"><p id="text">text</p></main>`;
    const name = get<HTMLInputElement>("name");
    name.focus();
    return name;
  };

  it("never takes focus the person moved", async () => {
    const name = form();
    busy(name);
    await settle();
    get("other").focus();
    name.disabled = false;
    await settle();
    expect(document.activeElement).toBe(get("other"));
  });

  it("leaves it be after a press anywhere, on the place it holds too", async () => {
    for (const pressed of ["text", null]) {
      const name = form();
      busy(name);
      await settle();
      const target = pressed ? get(pressed) : (name.parentElement as HTMLElement);
      target.dispatchEvent(new Event("pointerdown", { bubbles: true }));
      name.disabled = false;
      await settle();
      expect(document.activeElement).not.toBe(name);
    }
  });

  it("leaves focus the screen's own code placed", async () => {
    document.body.innerHTML = `<main><button type="button" id="a">A</button><button type="button" id="b">B</button></main>`;
    const a = get("a");
    a.focus();
    press(a);
    a.remove();
    get("b").focus();
    await settle();
    expect(document.activeElement).toBe(get("b"));
  });

  it("does nothing for a screen that changed by itself", async () => {
    document.body.innerHTML = `<main><p><button type="button" id="a">A</button></p></main>`;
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
});
