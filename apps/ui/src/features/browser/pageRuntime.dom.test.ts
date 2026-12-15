// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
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
