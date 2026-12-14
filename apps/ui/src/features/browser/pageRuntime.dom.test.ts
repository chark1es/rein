// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest";
import { type PageMethod, pageCall, pageRuntime } from "./pageRuntime";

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
