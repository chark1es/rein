// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  ERROR_WATCH_SCRIPT,
  errorWatch,
  FORM_WATCH_SCRIPT,
  lockRuntime,
  lockScript,
  type PageMethod,
  pageCall,
  pageRuntime,
} from "./pageRuntime";

/** Runs a call the way the desktop does: the text `browser_eval` evaluates. */
function run(method: PageMethod, args?: unknown): Record<string, unknown> {
  // Indirect, so the text runs in the page's global scope as `browser_eval` runs it.
  // biome-ignore lint/security/noGlobalEval: the test runs the exact text the shell sends into a page.
  const evaluate: (source: string) => unknown = globalThis.eval;
  return evaluate(pageCall(method, args)) as Record<string, unknown>;
}

afterEach(() => {
  document.body.innerHTML = "";
  document.title = "";
  delete (window as unknown as Record<string, unknown>).__reinBrowser;
});

describe("the page runtime", () => {
  it("is self-contained, so its text runs inside any page", () => {
    const source = pageRuntime.toString();
    // Nothing a bundler adds, and nothing from this module.
    for (const outside of ["__name", "__spread", "_extends", "import(", "require("]) {
      expect(source.includes(outside), outside).toBe(false);
    }
    expect(() => run("snapshot")).not.toThrow();
  });

  it("reads a page as accessibility text with refs, and never a password", () => {
    document.title = "Sign in";
    document.body.innerHTML = `
      <h1>Welcome</h1>
      <p>Hello <b>there</b></p>
      <label for="email">Email</label><input id="email" value="a@b.c">
      <input type="password" aria-label="Password" value="hunter2">
      <input type="hidden" value="csrf">
      <a href="/docs">Docs</a>
      <button disabled>Save</button>
      <div style="display:none"><button>Hidden</button></div>
      <script>var secret = 1;</script>`;
    const page = run("snapshot");
    const text = String(page.text);
    expect(page.title).toBe("Sign in");
    expect(text).toContain('- heading "Welcome" [level=1]');
    expect(text).toContain("- text: Hello");
    expect(text).toMatch(/textbox "Email" \[ref=e\d+\] value="a@b.c"/);
    expect(text).toMatch(/textbox "Password" \[ref=e\d+\] value=\(hidden\)/);
    expect(text).not.toContain("hunter2");
    expect(text).not.toContain("csrf");
    expect(text).not.toContain("Hidden");
    expect(text).not.toContain("secret");
    expect(text).toMatch(/link "Docs" \[ref=e\d+\] -> \/docs/);
    expect(text).toMatch(/button "Save" \[ref=e\d+\] disabled/);
  });

  it("cuts a long page and says so", () => {
    document.body.innerHTML = Array.from({ length: 400 }, (_, i) => `<p>Line ${i}</p>`).join("");
    const page = run("snapshot", { maxChars: 500 });
    expect(String(page.text).length).toBeLessThanOrEqual(500);
    expect(page.truncated).toBe(true);
  });

  it("clicks and types by ref, as a page's own handlers expect", () => {
    let clicks = 0;
    let typed = "";
    let submitted = false;
    document.body.innerHTML = `<form><input aria-label="Query"><button type="button">Go</button></form>`;
    const input = document.querySelector("input") as HTMLInputElement;
    const button = document.querySelector("button") as HTMLButtonElement;
    const form = document.querySelector("form") as HTMLFormElement;
    button.addEventListener("click", () => {
      clicks += 1;
    });
    input.addEventListener("input", () => {
      typed = input.value;
    });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      submitted = true;
    });
    const text = String(run("snapshot").text);
    const ref = (name: string) => new RegExp(`"${name}" \\[ref=(e\\d+)\\]`).exec(text)?.[1];
    expect(run("click", { ref: ref("Go") })).toEqual({ ok: true });
    expect(clicks).toBe(1);
    expect(run("type", { ref: ref("Query"), text: "tides", submit: true })).toEqual({ ok: true });
    expect(typed).toBe("tides");
    expect(submitted).toBe(true);
    // A ref the page no longer has is stale, not a click somewhere else.
    button.remove();
    expect(run("click", { ref: ref("Go") })).toEqual({ error: "stale" });
    expect(run("click", { ref: "e999" })).toEqual({ error: "stale" });
  });

  it("picks the element the person clicks, and Escape cancels", () => {
    document.body.innerHTML = `<main><button id="save">Save changes</button></main>`;
    expect(run("pickStart")).toEqual({ ok: true });
    expect(run("pickPoll")).toEqual({ state: "picking" });
    const button = document.getElementById("save") as HTMLButtonElement;
    let pageSawClick = false;
    button.addEventListener("click", () => {
      pageSawClick = true;
    });
    button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    // The pick swallows the click: the page's own handler never runs.
    expect(pageSawClick).toBe(false);
    const done = run("pickPoll") as { state: string; element: Record<string, unknown> };
    expect(done.state).toBe("done");
    expect(done.element.selector).toBe("#save");
    expect(done.element.text).toBe("Save changes");
    expect(done.element.role).toBe("button");
    expect(run("pickPoll")).toEqual({ state: "idle" });
    // The highlight is gone.
    expect(document.querySelector("[data-rein-browser]")).toBeNull();

    run("pickStart");
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(run("pickPoll")).toEqual({ state: "cancelled" });
  });

  it("locks the page for the agent and unlocks it for the person", () => {
    expect(run("lock", { on: true, label: "Claude Code is using this tab" })).toEqual({ ok: true });
    const cover = document.querySelector("[data-rein-browser]");
    expect(cover?.textContent).toBe("Claude Code is using this tab");
    run("lock", { on: false });
    expect(document.querySelector("[data-rein-browser]")).toBeNull();
  });
});

/** A frame inside the test's page: a page that is not the top one. */
function framedPage(): { win: Window; doc: Document } {
  const frame = document.createElement("iframe");
  document.body.appendChild(frame);
  const win = frame.contentWindow as Window;
  return { win, doc: win.document };
}

type Locked = Window & { __reinLock?: (on: boolean, words?: string) => void };

/** Hands the test's page back and removes its lock, so the next test starts clean. */
function unlock(): void {
  const win = window as Locked;
  win.__reinLock?.(false);
  delete win.__reinLock;
  if (!document.body) document.documentElement.appendChild(document.createElement("body"));
}

/** Input the person makes: the browser marks it trusted, a script's is not. */
const PERSON = Symbol("person");
const fromPerson = (event: Event) => (event as unknown as Record<symbol, boolean>)[PERSON] === true;
function personKey(target: EventTarget, win: Window): boolean {
  const event = new (win as unknown as typeof globalThis).KeyboardEvent("keydown", {
    key: "a",
    bubbles: true,
    cancelable: true,
  });
  (event as unknown as Record<symbol, boolean>)[PERSON] = true;
  return target.dispatchEvent(event);
}

describe("an agent's tab's lock", () => {
  afterEach(unlock);

  it("is self-contained, so the shell can install its text in any page", () => {
    const source = lockRuntime.toString();
    for (const outside of ["__name", "__spread", "_extends", "import(", "require("]) {
      expect(source.includes(outside), outside).toBe(false);
    }
    // The exact text the shell installs runs and leaves the lock in place.
    // biome-ignore lint/security/noGlobalEval: the test runs the exact text the shell installs.
    const evaluate: (source: string) => unknown = globalThis.eval;
    evaluate(lockScript("n0", "Busy"));
    expect(typeof (window as Locked).__reinLock).toBe("function");
    expect(document.querySelector("[data-rein-browser]")?.textContent).toBe("Busy");
  });

  it("holds the person's input from the start of a slow page, before it has a body", async () => {
    document.documentElement.removeChild(document.body);
    lockRuntime(window, document, "n1", "Claude Code is using this tab", fromPerson);
    // The page is still loading: no body yet, but the person's typing is held.
    const early = document.createElement("input");
    document.documentElement.appendChild(early);
    let pageHeard = 0;
    early.addEventListener("keydown", () => {
      pageHeard += 1;
    });
    personKey(early, window);
    expect(pageHeard).toBe(0);
    // The body arrives later; the cover follows it.
    document.documentElement.appendChild(document.createElement("body"));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(document.body.querySelector("[data-rein-browser]")?.textContent).toBe(
      "Claude Code is using this tab",
    );
    // An agent's own typing (by script, untrusted) still reaches the page.
    early.dispatchEvent(new KeyboardEvent("keydown", { key: "b", bubbles: true }));
    expect(pageHeard).toBe(1);
    // Given back to the person: their input reaches the page, and the cover goes.
    (window as Locked).__reinLock?.(false);
    personKey(early, window);
    expect(pageHeard).toBe(2);
    expect(document.querySelector("[data-rein-browser]")).toBeNull();
    early.remove();
  });

  it("holds input in a framed page until its parent says the tab is handed over", () => {
    lockRuntime(window, document, "n2", "Busy", fromPerson);
    const inner = framedPage();
    lockRuntime(inner.win, inner.doc, "n2", "Busy", fromPerson);
    const field = inner.doc.createElement("input");
    inner.doc.body.appendChild(field);
    let pageHeard = 0;
    field.addEventListener("keydown", () => {
      pageHeard += 1;
    });
    // A frame has no cover of its own, but its input is held all the same.
    expect(inner.doc.querySelector("[data-rein-browser]")).toBeNull();
    personKey(field, inner.win);
    expect(pageHeard).toBe(0);
    // The top frame passes a hand-over on to its frames.
    const told: unknown[] = [];
    const frameWindow = window.frames[0] as Window;
    const post = frameWindow.postMessage;
    frameWindow.postMessage = ((data: unknown) => {
      told.push(data);
    }) as Window["postMessage"];
    (window as Locked).__reinLock?.(false);
    frameWindow.postMessage = post;
    expect(told).toEqual([{ __reinLock: "n2", on: false }]);
    // A message without the tab's nonce, or not from the parent, changes nothing.
    const message = (data: unknown, source: unknown) =>
      inner.win.dispatchEvent(
        new (inner.win as unknown as typeof globalThis).MessageEvent("message", {
          data,
          source: source as Window,
        }),
      );
    message({ __reinLock: "guess", on: false }, inner.win.parent);
    message({ __reinLock: "n2", on: false }, inner.win);
    personKey(field, inner.win);
    expect(pageHeard).toBe(0);
    // The parent's word, with the nonce, lets the person in.
    message({ __reinLock: "n2", on: false }, inner.win.parent);
    personKey(field, inner.win);
    expect(pageHeard).toBe(1);
  });

  it("is moved by the runtime's lock call when the shell installed it", () => {
    lockRuntime(window, document, "n3", "Busy", fromPerson);
    run("lock", { on: true, label: "Codex is using this tab" });
    // One cover, not a second one drawn by the runtime.
    expect(document.body.querySelectorAll(":scope > [data-rein-browser]")).toHaveLength(1);
    expect(document.querySelector("[data-rein-browser]")?.textContent).toBe(
      "Codex is using this tab",
    );
    run("lock", { on: false });
    expect(document.querySelector("[data-rein-browser]")).toBeNull();
  });

  it("tells which URL a page's frame loads", () => {
    const frame = document.createElement("iframe");
    frame.src = "https://example.com/widget";
    document.body.appendChild(frame);
    expect(run("frameOf", { url: "https://example.com/widget" })).toEqual({ frame: true });
    expect(run("frameOf", { url: "http://localhost:5173/" })).toEqual({ frame: false });
  });
});

describe("an agent's hands on a page (ADR-259)", () => {
  /** The ref of the element named `name` in a fresh snapshot. */
  const refOf = (name: string): string | undefined =>
    new RegExp(`"${name}" \\[ref=(e\\d+)\\]`).exec(String(run("snapshot").text))?.[1];
  const type = (name: string, text: string, submit = false) =>
    run("type", { ref: refOf(name), text, submit });

  it("lists a list's options and chooses one by its value or its name", () => {
    document.body.innerHTML = `
      <select aria-label="Colour">
        <option value="r">Red</option>
        <option value="b">  Dark
          blue </option>
        <option value="g" disabled>Green</option>
      </select>`;
    const list = document.querySelector("select") as HTMLSelectElement;
    const heard: string[] = [];
    list.addEventListener("change", () => heard.push(list.value));
    expect(String(run("snapshot").text)).toMatch(
      /combobox "Colour" \[ref=e\d+\] value="Red" options=\["Red", "Dark blue", "Green" disabled\]/,
    );
    expect(type("Colour", "Dark blue")).toEqual({ ok: true });
    expect(type("Colour", "r")).toEqual({ ok: true });
    expect(heard).toEqual(["b", "r"]);
    // No such option, or one the page does not offer: nothing changes.
    expect(type("Colour", "Teal")).toEqual({ error: "no_option", options: ["Red", "Dark blue"] });
    expect(type("Colour", "Green")).toMatchObject({ error: "no_option" });
    expect(list.value).toBe("r");
    expect(heard).toHaveLength(2);
  });

  it("says when a control takes no text or no click", () => {
    document.body.innerHTML = `
      <input type="checkbox" aria-label="Agree" value="yes">
      <input aria-label="Total" value="10" readonly>
      <input aria-label="Off" disabled>
      <fieldset disabled><button aria-label="Pay">Pay</button></fieldset>
      <input type="number" aria-label="Count" value="3">
      <a href="#x" aria-label="More">More</a>`;
    const count = document.querySelector("[type=number]") as HTMLInputElement;
    let clicks = 0;
    document.querySelector("button")?.addEventListener("click", () => {
      clicks += 1;
    });
    expect(type("Agree", "no")).toEqual({ error: "not_editable" });
    expect((document.querySelector("[type=checkbox]") as HTMLInputElement).value).toBe("yes");
    expect(type("Total", "11")).toEqual({ error: "read_only" });
    expect(type("Off", "x")).toEqual({ error: "disabled" });
    expect(run("click", { ref: refOf("Pay") })).toEqual({ error: "disabled" });
    expect(clicks).toBe(0);
    expect(type("More", "x")).toEqual({ error: "not_editable" });
    // A value the field would silently drop is refused, and the old one kept.
    expect(type("Count", "many")).toEqual({ error: "bad_value" });
    expect(count.value).toBe("3");
    expect(type("Count", "12")).toEqual({ ok: true });
    expect(count.value).toBe("12");
    const text = String(run("snapshot").text);
    expect(text).toMatch(/"Total" \[ref=e\d+\] value="10" read-only/);
    expect(text).toMatch(/"Pay" \[ref=e\d+\] disabled/);
  });

  it("types into a rich editor as an edit it can hear, else by its text", () => {
    document.body.innerHTML = `<div contenteditable="true" aria-label="Note"><p>old</p></div>`;
    const editor = document.querySelector("[contenteditable]") as HTMLElement;
    const page = document as unknown as { execCommand?: (...args: unknown[]) => boolean };
    const commands: unknown[] = [];
    page.execCommand = (command, _ui, value) => {
      commands.push([command, value, String(window.getSelection())]);
      return true;
    };
    try {
      expect(type("Note", "new")).toEqual({ ok: true });
      expect(type("Note", "")).toEqual({ ok: true });
    } finally {
      delete page.execCommand;
    }
    // The whole text was selected; the editor's own elements were left alone.
    expect(commands).toEqual([
      ["insertText", "new", "old"],
      ["delete", "", "old"],
    ]);
    expect(editor.innerHTML).toBe("<p>old</p>");
    // An engine without it: the text itself, as before.
    expect(type("Note", "plain")).toEqual({ ok: true });
    expect(editor.textContent).toBe("plain");
  });

  it("passes its own lock while it edits a rich text field, and only then", () => {
    lockRuntime(window, document, "n9", "Busy", () => true);
    document.body.insertAdjacentHTML(
      "beforeend",
      `<div contenteditable="true" aria-label="Note">old</div>`,
    );
    const editor = document.querySelector("[contenteditable]") as HTMLElement;
    let heard = 0;
    editor.addEventListener("beforeinput", () => {
      heard += 1;
    });
    const edit = () =>
      editor.dispatchEvent(new Event("beforeinput", { bubbles: true, cancelable: true }));
    const page = document as unknown as { execCommand?: () => boolean };
    page.execCommand = edit;
    try {
      type("Note", "new");
    } finally {
      delete page.execCommand;
    }
    expect(heard).toBe(1);
    edit();
    expect(heard).toBe(1);
    unlock();
  });

  it("presses keys, doing what a browser does when the page leaves them alone", () => {
    document.body.innerHTML = `
      <form><input aria-label="Query"></form>
      <button aria-label="Go">Go</button>
      <input type="checkbox" aria-label="Agree">
      <dialog open><p>Sure?</p></dialog>`;
    const keys: string[] = [];
    for (const kind of ["keydown", "keypress", "keyup"]) {
      document.addEventListener(kind, (event) => keys.push(event.type), { once: true });
    }
    let submitted = 0;
    document.querySelector("form")?.addEventListener("submit", (event) => {
      event.preventDefault();
      submitted += 1;
    });
    let clicks = 0;
    const go = document.querySelector("button") as HTMLButtonElement;
    go.addEventListener("click", () => {
      clicks += 1;
    });
    const dialog = document.querySelector("dialog") as HTMLDialogElement;
    // jsdom has no `close()`.
    dialog.close = () => dialog.removeAttribute("open");

    expect(run("press", { ref: refOf("Query"), key: "Enter" })).toEqual({ ok: true });
    expect(keys).toEqual(["keydown", "keypress", "keyup"]);
    expect(submitted).toBe(1);
    run("press", { ref: refOf("Go"), key: "Space" });
    run("press", { ref: refOf("Go"), key: "Enter" });
    expect(clicks).toBe(2);
    run("press", { ref: refOf("Agree"), key: "Space" });
    expect((document.querySelector("[type=checkbox]") as HTMLInputElement).checked).toBe(true);
    // Without an element it goes to whatever has the keyboard.
    run("press", { key: "Escape" });
    expect(dialog.hasAttribute("open")).toBe(false);
    // A page that takes the key keeps it.
    go.addEventListener("keydown", (event) => event.preventDefault());
    run("press", { ref: refOf("Go"), key: "Enter" });
    expect(clicks).toBe(2);
    expect(run("press", { ref: "e999", key: "Enter" })).toEqual({ error: "stale" });
  });

  it("scrolls the page or the box around an element, and says where it is", () => {
    document.body.innerHTML = `<div id="box" style="overflow-y:auto"><button>In</button></div>`;
    const sized = (el: Element, client: number, all: number) => {
      Object.defineProperty(el, "clientHeight", { value: client, configurable: true });
      Object.defineProperty(el, "scrollHeight", { value: all, configurable: true });
      el.scrollTo = ((to: ScrollToOptions) => {
        el.scrollTop = Math.max(0, Math.min(all - client, to.top ?? 0));
      }) as typeof el.scrollTo;
    };
    const page = document.documentElement;
    const box = document.getElementById("box") as HTMLElement;
    sized(page, 1000, 5000);
    sized(box, 100, 300);
    try {
      expect(run("scroll", { direction: "down" })).toMatchObject({ ok: true, y: 850, maxY: 4000 });
      expect(run("scroll", { direction: "bottom" })).toMatchObject({ y: 4000 });
      expect(run("scroll", { ref: refOf("In"), direction: "down" })).toMatchObject({
        ok: true,
        y: 85,
        maxY: 200,
      });
      expect(page.scrollTop).toBe(4000);
      expect(run("scroll", { direction: "sideways" })).toEqual({ error: "bad_direction" });
      expect(run("scroll", { ref: "e999" })).toEqual({ error: "stale" });
    } finally {
      page.scrollTop = 0;
      for (const key of ["clientHeight", "scrollHeight", "scrollTo"])
        Reflect.deleteProperty(page, key);
    }
  });

  it("finds text the page shows, whatever its case, and none it hides", () => {
    document.body.innerHTML = `
      <p>All   changes <b>SAVED</b></p>
      <p style="display:none">Secret</p>
      <script>var word = "scripted";</script>
      <div id="host"></div>`;
    const inner = (document.getElementById("host") as HTMLElement).attachShadow({ mode: "open" });
    inner.innerHTML = "<p>In the shadow</p>";
    run("lock", { on: true, label: "Claude Code is using this tab" });
    const found = (text: string) => run("hasText", { text }).found;
    expect(found("all changes saved")).toBe(true);
    expect(found("in the shadow")).toBe(true);
    for (const text of ["Secret", "scripted", "is using this tab", "", "Unsaved"]) {
      expect(found(text), text).toBe(false);
    }
    run("lock", { on: false });
  });
});

describe("the note of a page's errors (ADR-259)", () => {
  type Noted = Window & { __reinErrors?: unknown };
  /** A page of its own that counts as the top one, and what its console wrote. */
  function page() {
    const target = new EventTarget() as EventTarget & Record<string, unknown>;
    const written: unknown[][] = [];
    target.top = target;
    target.Error = Error;
    const write = (...args: unknown[]) => written.push(args);
    target.console = { error: write, warn: write };
    errorWatch(target);
    const log = target.__reinErrors as { kind: string; text: string; times: number }[];
    const send = (kind: string, fields: object) =>
      target.dispatchEvent(Object.assign(new Event(kind), fields));
    return { log, send, written, console: target.console as Console };
  }

  it("is self-contained, and its errors end the snapshot", () => {
    const source = errorWatch.toString();
    for (const outside of ["__name", "__spread", "_extends", "import(", "require("]) {
      expect(source.includes(outside), outside).toBe(false);
    }
    const write = console.error;
    console.error = () => undefined;
    try {
      // biome-ignore lint/security/noGlobalEval: the test runs the exact text the shell installs.
      (globalThis.eval as (source: string) => unknown)(ERROR_WATCH_SCRIPT);
      console.error("No route\n  matches", { secret: 1 });
      console.error("No route\n  matches", { secret: 1 });
    } finally {
      console.error = write;
    }
    expect((window as Noted).__reinErrors).toHaveLength(1);
    expect(run("snapshot").errors).toEqual([
      "console.error: No route matches [object Object] (2 times)",
    ]);
  });

  it("notes what nobody caught, what did not load, and still writes to the console", () => {
    const { log, send, written, console: con } = page();
    send("error", {
      message: "Uncaught TypeError: x is null",
      filename: "http://localhost:5173/app.js",
      lineno: 12,
    });
    send("unhandledrejection", { reason: new RangeError("too far") });
    con.warn("careful", 3, null);
    expect(log.map((entry) => `${entry.kind}|${entry.text}`)).toEqual([
      "uncaught|TypeError: x is null (http://localhost:5173/app.js:12)",
      "unhandled rejection|RangeError: too far",
      "console.warn|careful 3 null",
    ]);
    expect(written).toEqual([["careful", 3, null]]);
  });

  it("keeps the last fifty, each cut short", () => {
    const { log, console: con } = page();
    for (let i = 0; i < 200; i += 1) con.error(`${i} ${"x".repeat(2000)}`);
    expect(log).toHaveLength(50);
    expect(log[0]?.text.startsWith("150 ")).toBe(true);
    expect(log.every((entry) => entry.text.length <= 500)).toBe(true);
  });
});

describe("the note of the forms a page sends", () => {
  // biome-ignore lint/security/noGlobalEval: the test runs the exact text the shell installs in a page.
  const install = () => (globalThis.eval as (source: string) => unknown)(FORM_WATCH_SCRIPT);
  const here = (path: string) => new URL(path, window.location.href).href;

  // jsdom cannot navigate, and says so for every form a test sends.
  let quiet: { mockRestore: () => void } | null = null;
  beforeEach(() => {
    const report = console.error.bind(console);
    quiet = vi.spyOn(console, "error").mockImplementation((...args: unknown[]) => {
      if (String(args[0]).startsWith("Not implemented")) return;
      report(...args);
    });
  });
  afterEach(() => {
    quiet?.mockRestore();
  });

  it("tells a form's POST from a link, so only a GET is sent again", () => {
    install();
    document.body.innerHTML = `
      <form id="in" method="POST" action="/login"><button id="go">Go</button></form>
      <form id="find" action="/search"><input name="q"></form>`;
    (document.getElementById("go") as HTMLButtonElement).click();
    expect(run("formSent", { url: `${here("/login")}#top` })).toEqual({ method: "post" });
    // A GET form, and an address no form went to (a link, a redirect).
    (document.getElementById("find") as HTMLFormElement).requestSubmit();
    expect(run("formSent", { url: here("/search") })).toEqual({ method: "get" });
    expect(run("formSent", { url: here("/elsewhere") })).toEqual({ method: null });
  });

  it("answers once for each form sent, so a later link to the same address is a link", () => {
    install();
    document.body.innerHTML = `<form id="in" method="POST" action="/login"><button id="go">Go</button></form>`;
    (document.getElementById("go") as HTMLButtonElement).click();
    expect(run("formSent", { url: here("/login") })).toEqual({ method: "post" });
    expect(run("formSent", { url: here("/login") })).toEqual({ method: null });
  });

  it("notes nothing for a form the page's own handler cancelled", () => {
    install();
    document.body.innerHTML = `<form id="in" method="POST" action="/login"><button id="go">Go</button></form>`;
    // A single-page app sends the form itself and cancels the browser's send.
    const form = document.getElementById("in") as HTMLFormElement;
    form.addEventListener("submit", (event) => event.preventDefault());
    (document.getElementById("go") as HTMLButtonElement).click();
    // A later link to the same address is a link, not a form.
    expect(run("formSent", { url: here("/login") })).toEqual({ method: null });
  });

  it("notes where a form finally went when the page's handler changed it", () => {
    install();
    document.body.innerHTML = `
      <form id="in" method="POST" action="/a"><button id="go">Go</button></form>
      <form id="find" action="/search"><button id="look">Look</button></form>`;
    const signIn = document.getElementById("in") as HTMLFormElement;
    signIn.addEventListener("submit", () => {
      signIn.action = "/b";
    });
    (document.getElementById("go") as HTMLButtonElement).click();
    expect(run("formSent", { url: here("/a") })).toEqual({ method: null });
    expect(run("formSent", { url: here("/b") })).toEqual({ method: "post" });
    // A handler that turns a GET form into a POST.
    const find = document.getElementById("find") as HTMLFormElement;
    find.addEventListener("submit", () => {
      find.method = "post";
    });
    (document.getElementById("look") as HTMLButtonElement).click();
    expect(run("formSent", { url: here("/search") })).toEqual({ method: "post" });
  });

  it("notes a button's own method and a script's form.submit()", () => {
    install();
    document.body.innerHTML = `
      <form id="f" action="/a"><button id="b" formmethod="post" formaction="/b">B</button></form>`;
    const form = document.getElementById("f") as HTMLFormElement;
    (document.getElementById("b") as HTMLButtonElement).click();
    expect(run("formSent", { url: here("/b") })).toEqual({ method: "post" });
    form.method = "post";
    try {
      form.submit();
    } catch {
      // jsdom does not navigate; the note is taken before.
    }
    expect(run("formSent", { url: here("/a") })).toEqual({ method: "post" });
  });
});
