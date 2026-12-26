// @vitest-environment jsdom

/**
 * What an agent does to a page (ADR-275), run as the text the desktop
 * evaluates in it.
 */

import { afterEach, describe, expect, it, vi } from "vitest";
import { evaluateCall, type PageMethod, pageCall } from "./pageRuntime";

// Indirect, so the text runs in the page's global scope as `browser_eval` runs it.
// biome-ignore lint/security/noGlobalEval: the test runs the exact text the shell sends into a page.
const evaluate: (source: string) => unknown = globalThis.eval;

type Answer = Record<string, unknown>;
const run = (method: PageMethod, args?: unknown) => evaluate(pageCall(method, args)) as Answer;
const script = (body: string) => evaluate(evaluateCall(body)) as Answer;

const page = (html: string) => {
  document.body.innerHTML = html;
  return String(run("snapshot").text);
};
/** The ref a fresh snapshot gives the control named `name`. */
const ref = (name: string): string => {
  const match = new RegExp(`"${name}" \\[ref=(e\\d+)\\]`).exec(String(run("snapshot").text));
  if (!match?.[1]) throw new Error(`no ${name} in the snapshot`);
  return match[1];
};
const get = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
/** The events `el` hears, in order, with whatever `read` takes from each. */
const heard = (el: EventTarget, kinds: string[], read: (event: Event) => unknown = () => null) => {
  const log: unknown[] = [];
  for (const kind of kinds) {
    el.addEventListener(kind, (event) => {
      const more = read(event);
      log.push(more === null ? event.type : [event.type, more]);
    });
  }
  return log;
};

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
  for (const style of document.querySelectorAll("style")) style.remove();
  delete (window as unknown as Answer).__reinBrowser;
});

describe("clicks", () => {
  it("right and middle clicks are no plain click", () => {
    page(`<button id="b">Row</button>`);
    const log = heard(get("b"), ["click", "auxclick", "contextmenu", "mousedown"], (event) =>
      [(event as MouseEvent).button, (event as MouseEvent).buttons].join(),
    );
    expect(run("click", { ref: ref("Row"), button: "right" })).toEqual({ ok: true });
    expect(log).toEqual([
      ["mousedown", "2,2"],
      ["auxclick", "2,0"],
      ["contextmenu", "2,0"],
    ]);
    log.length = 0;
    run("click", { ref: ref("Row"), button: "middle" });
    expect(log).toEqual([
      ["mousedown", "1,4"],
      ["auxclick", "1,0"],
    ]);
  });

  it("counts a double click and holds the modifiers", () => {
    page(`<button id="b">Row</button>`);
    const log = heard(get("b"), ["click", "dblclick"], (event) => {
      const { detail, shiftKey, ctrlKey } = event as MouseEvent;
      return [detail, shiftKey, ctrlKey].join();
    });
    run("click", { ref: ref("Row"), count: 2, modifiers: ["shift"] });
    expect(log).toEqual([
      ["click", "1,true,false"],
      ["click", "2,true,false"],
      ["dblclick", "2,true,false"],
    ]);
  });

  it("still does what a click does: a modified one checks its box", () => {
    page(`<input type="checkbox" id="c" aria-label="Agree">`);
    run("click", { ref: ref("Agree"), modifiers: ["control"] });
    expect(get<HTMLInputElement>("c").checked).toBe(true);
  });

  it("opens no file window, and says a picker was asked for", () => {
    page(`<input type="file" id="f" hidden><button id="b">Attach</button>`);
    const input = get<HTMLInputElement>("f");
    const original = HTMLInputElement.prototype.click;
    let reached = 0;
    input.addEventListener("click", () => {
      reached += 1;
    });
    get("b").addEventListener("click", () => input.click());
    expect(run("click", { ref: ref("Attach") })).toEqual({ ok: true, picker: true });
    expect(reached).toBe(0);
    // The page has its own method back.
    expect(HTMLInputElement.prototype.click).toBe(original);
    input.click();
    expect(reached).toBe(1);
  });
});

describe("hovering", () => {
  it("tells the page and shows what its :hover rules show, until it moves on", () => {
    const style = document.createElement("style");
    style.textContent = `
      .menu ul { display: none }
      .menu:hover ul { display: block }
      @media print { .menu:hover ul { display: none } }`;
    document.head.appendChild(style);
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query !== "print" }));
    page(`<div class="menu" id="m"><button id="b">File</button><ul id="u"><li>Open</li></ul></div>
      <button id="other">Other</button>`);
    const over = heard(get("b"), ["pointerover", "mouseover", "mousemove", "mouseout"]);
    const parent = heard(get("m"), ["mouseenter", "mouseleave"]);
    const shown = () => getComputedStyle(get("u")).display;
    expect(shown()).toBe("none");
    expect(run("hover", { ref: ref("File") })).toEqual({ ok: true });
    expect(over).toEqual(["pointerover", "mouseover", "mousemove"]);
    expect(parent).toEqual(["mouseenter"]);
    expect(shown()).toBe("block");
    // The menu it revealed is in the next snapshot.
    expect(String(run("snapshot").text)).toContain("Open");
    run("hover", { ref: ref("Other") });
    expect(over.at(-1)).toBe("mouseout");
    expect(parent).toEqual(["mouseenter", "mouseleave"]);
    expect(shown()).toBe("none");
    expect(run("hover", { ref: "e999" })).toEqual({ error: "stale" });
  });

  it("keeps a hovered menu open for a click inside it", () => {
    page(`<div id="m"><button>File</button><button id="open">Open</button></div>`);
    const left = heard(get("m"), ["mouseleave"]);
    run("hover", { ref: ref("File") });
    run("click", { ref: ref("Open") });
    expect(left).toEqual([]);
    expect(get("open").hasAttribute("data-rein-hover")).toBe(true);
  });
});

describe("dragging", () => {
  const steps = (from: string, to: string) =>
    (["start", "over", "drop"] as const).map((step) => run("drag", { step, from, to }));

  class FakeTransfer {
    data = new Map<string, string>();
    setData(type: string, value: string) {
      this.data.set(type, value);
    }
    getData(type: string) {
      return this.data.get(type) ?? "";
    }
  }
  /** jsdom has no drag events. */
  class FakeDrag extends MouseEvent {
    dataTransfer: unknown;
    constructor(type: string, init: MouseEventInit & { dataTransfer?: unknown }) {
      super(type, init);
      this.dataTransfer = init.dataTransfer;
    }
  }

  it("moves the pointer from one element to the other for a page that follows it", () => {
    page(`<button id="a">Card</button><button id="b">Done</button>`);
    const from = heard(get("a"), ["pointerdown", "mousedown", "mouseup"]);
    const to = heard(get("b"), ["pointerup", "mouseup"]);
    let moves = 0;
    document.addEventListener("pointermove", () => {
      moves += 1;
    });
    const answers = steps(ref("Card"), ref("Done"));
    expect(answers).toEqual([{ ok: true }, { ok: true }, { ok: true, taken: true }]);
    expect(from).toEqual(["pointerdown", "mousedown"]);
    expect(to).toEqual(["pointerup", "mouseup"]);
    expect(moves).toBe(5);
  });

  it("carries a draggable element's data to a target that takes it", () => {
    vi.stubGlobal("DataTransfer", FakeTransfer);
    vi.stubGlobal("DragEvent", FakeDrag);
    page(`<button id="a" draggable="true">Card</button><button id="b">Done</button>
      <button id="c">Wall</button>`);
    Object.defineProperty(get("a"), "draggable", { value: true });
    let dropped = "";
    get("a").addEventListener("dragstart", (event) => {
      (event as unknown as FakeDrag & { dataTransfer: FakeTransfer }).dataTransfer.setData(
        "text/plain",
        "card 7",
      );
    });
    const ends = heard(get("a"), ["dragend"]);
    get("b").addEventListener("dragover", (event) => event.preventDefault());
    get("b").addEventListener("drop", (event) => {
      dropped = (event as unknown as { dataTransfer: FakeTransfer }).dataTransfer.getData(
        "text/plain",
      );
    });
    expect(steps(ref("Card"), ref("Done")).at(-1)).toEqual({ ok: true, taken: true });
    expect(dropped).toBe("card 7");
    // A target that does not take it gets no drop.
    const wall = heard(get("c"), ["drop", "dragleave"]);
    expect(steps(ref("Card"), ref("Wall")).at(-1)).toEqual({ ok: true, taken: false });
    expect(wall).toEqual(["dragleave"]);
    expect(ends).toEqual(["dragend", "dragend"]);
  });

  it("lets go of rein's cover during a drag and puts it back", () => {
    page(`<button id="a">Card</button><button id="b">Done</button>`);
    run("lock", { on: true, label: "Busy" });
    const cover = document.querySelector("[data-rein-browser]") as HTMLElement;
    const [from, to] = [ref("Card"), ref("Done")];
    run("drag", { step: "start", from, to });
    expect(cover.style.pointerEvents).toBe("none");
    run("drag", { step: "cancel" });
    expect(cover.style.pointerEvents).toBe("");
    expect(run("drag", { step: "drop" })).toEqual({ error: "no_drag" });
    run("lock", { on: false });
  });
});

describe("dropdowns", () => {
  const COLORS = `<label for="s">Color</label><select id="s">
    <option value="r">Red</option><option value="g">Green</option>
    <option value="b" disabled>Blue</option></select>`;

  it("chooses by value or label, and tells the page", () => {
    expect(page(COLORS)).toContain('value="Red" options=["Red", "Green", "Blue" disabled]');
    const select = get<HTMLSelectElement>("s");
    const log = heard(select, ["input", "change"], () => select.value);
    expect(run("select", { ref: ref("Color"), values: ["Green"] })).toEqual({
      ok: true,
      selected: ["Green"],
    });
    expect(run("select", { ref: ref("Color"), values: ["r"] })).toMatchObject({ ok: true });
    expect(log).toEqual([
      ["input", "g"],
      ["change", "g"],
      ["input", "r"],
      ["change", "r"],
    ]);
  });

  it("changes nothing for an option that is not there or cannot be chosen", () => {
    page(COLORS);
    const select = get<HTMLSelectElement>("s");
    expect(run("select", { ref: ref("Color"), values: ["Pink"] })).toEqual({
      error: "no_option",
      missing: "Pink",
      options: ["Red", "Green", "Blue"],
    });
    expect(run("select", { ref: ref("Color"), values: ["Blue"] })).toEqual({ error: "disabled" });
    expect(run("select", { ref: ref("Color"), values: ["r", "g"] })).toEqual({
      error: "one_option",
    });
    expect(select.value).toBe("r");
    page(`<button>Go</button>`);
    expect(run("select", { ref: ref("Go"), values: ["r"] })).toEqual({ error: "not_select" });
  });

  it("replaces the choice where several are allowed", () => {
    page(`<select multiple aria-label="Tags" id="s"><option selected>a</option><option>b</option>
      <option>c</option></select>`);
    run("select", { ref: ref("Tags"), values: ["b", "c"] });
    expect(Array.from(get<HTMLSelectElement>("s").selectedOptions, (o) => o.value)).toEqual([
      "b",
      "c",
    ]);
  });
});

describe("keys", () => {
  const field = (html = `<input id="i" aria-label="Name" value="abc">`) => {
    page(html);
    const input = get<HTMLInputElement>("i");
    input.focus();
    return input;
  };

  it("sends the key with its code and modifiers", () => {
    const input = field();
    const log = heard(input, ["keydown", "keypress", "keyup"], (event) => {
      const { key, code, ctrlKey } = event as KeyboardEvent;
      return [key, code, ctrlKey].join();
    });
    run("press", { key: "k", modifiers: ["control"] });
    expect(log).toEqual([
      ["keydown", "k,KeyK,true"],
      ["keyup", "k,KeyK,true"],
    ]);
    // A shortcut types nothing.
    expect(input.value).toBe("abc");
  });

  it("types, moves the caret and deletes where it is", () => {
    const input = field();
    input.setSelectionRange(3, 3);
    run("press", { key: "ArrowLeft" });
    run("press", { key: "x", modifiers: ["shift"] });
    expect(input.value).toBe("abXc");
    run("press", { key: "Backspace" });
    run("press", { key: "Home" });
    run("press", { key: "Delete" });
    expect(input.value).toBe("bc");
    run("press", { key: "a", modifiers: ["meta"] });
    run("press", { key: "z" });
    expect(input.value).toBe("z");
  });

  it("edits a rich text field through its own lock", () => {
    page(`<div id="d" contenteditable="true" tabindex="0" aria-label="Note">old</div>`);
    let passed: unknown = null;
    const lock = Object.assign(() => undefined, { inserting: false });
    vi.stubGlobal("__reinLock", lock);
    const commands: unknown[] = [];
    const host = document as unknown as { execCommand?: (...args: unknown[]) => boolean };
    host.execCommand = (command, _ui, value) => {
      passed = lock.inserting;
      commands.push([command, value]);
      return true;
    };
    try {
      run("press", { ref: ref("Note"), key: "x" });
      run("press", { ref: ref("Note"), key: "Backspace" });
    } finally {
      delete host.execCommand;
    }
    expect(commands).toEqual([
      ["insertText", "x"],
      ["delete", ""],
    ]);
    expect([passed, lock.inserting]).toEqual([true, false]);
  });

  it("does nothing more when the page takes the key", () => {
    const input = field();
    input.addEventListener("keydown", (event) => event.preventDefault());
    run("press", { key: "x" });
    expect(input.value).toBe("abc");
  });

  it("submits with Enter, presses with Space and moves on with Tab", () => {
    page(`<form id="f"><input id="i" aria-label="Name"><button id="go">Send</button></form>
      <input type="checkbox" id="c" aria-label="Agree">`);
    let sent = 0;
    get("f").addEventListener("submit", (event) => {
      event.preventDefault();
      sent += 1;
    });
    run("press", { ref: ref("Name"), key: "Enter" });
    expect(sent).toBe(1);
    // The space bar by either name.
    run("press", { ref: ref("Agree"), key: "Space" });
    expect(get<HTMLInputElement>("c").checked).toBe(true);
    get<HTMLInputElement>("c").checked = false;
    get("i").focus();
    run("press", { key: "Tab" });
    expect(document.activeElement).toBe(get("go"));
    run("press", { key: "Tab" });
    expect(document.activeElement).toBe(get("c"));
    run("press", { key: " " });
    expect(get<HTMLInputElement>("c").checked).toBe(true);
    run("press", { key: "Tab", modifiers: ["shift"] });
    expect(document.activeElement).toBe(get("go"));
  });

  it("steps a dropdown past an option that cannot be chosen", () => {
    page(`<select id="s" aria-label="Color"><option>a</option><option disabled>b</option>
      <option>c</option></select>`);
    run("press", { ref: ref("Color"), key: "ArrowDown" });
    expect(get<HTMLSelectElement>("s").value).toBe("c");
  });
});

describe("scrolling", () => {
  /** jsdom lays nothing out: gives an element a size and content to scroll. */
  const tall = (el: Element, height: number, content: number) => {
    for (const [name, value] of [
      ["clientHeight", height],
      ["scrollHeight", content],
      ["clientWidth", 100],
      ["scrollWidth", 100],
    ] as const) {
      Object.defineProperty(el, name, { value, configurable: true });
    }
    (el as HTMLElement).scrollTo = ((to: ScrollToOptions) => {
      el.scrollTop = Math.max(0, Math.min(content - height, to.top ?? 0));
    }) as HTMLElement["scrollTo"];
  };

  it("scrolls the container an element is in, by a distance or to an end", () => {
    page(`<div id="list" style="overflow-y:auto"><button>Row</button></div>`);
    const list = get("list");
    tall(list, 100, 500);
    expect(run("scroll", { ref: ref("Row"), dy: 150 })).toMatchObject({ y: 150, maxY: 400 });
    expect(run("scroll", { ref: ref("Row"), to: "bottom" })).toMatchObject({ y: 400 });
    expect(run("scroll", { ref: ref("Row"), to: "top" })).toMatchObject({ y: 0 });
  });

  it("finds the pane that scrolls when the page itself does not", () => {
    page(`<main id="pane" style="overflow-y:auto"><p>Text</p></main>`);
    tall(get("pane"), 600, 2000);
    expect(run("scroll", { dy: 300 })).toMatchObject({ ok: true, y: 300 });
    expect(get("pane").scrollTop).toBe(300);
  });

  it("brings an element alone into view", () => {
    page(`<button id="b">Row</button>`);
    const into = vi.fn();
    get("b").scrollIntoView = into;
    expect(run("scroll", { ref: ref("Row") })).toMatchObject({ ok: true });
    expect(into).toHaveBeenCalledOnce();
  });
});

describe("uploads", () => {
  /** jsdom has no DataTransfer, and lets only a FileList into an input. */
  const files = () => {
    class Transfer {
      files: File[] = [];
      items = { add: (file: File) => this.files.push(file) };
    }
    vi.stubGlobal("DataTransfer", Transfer);
  };
  const holds = (input: HTMLInputElement) => {
    let held: File[] = [];
    Object.defineProperty(input, "files", {
      get: () => held,
      set: (next: File[]) => {
        held = next;
      },
    });
    return () => held;
  };
  const put = (text: string, file = 0, id = "u1") =>
    run("filePart", { id, file, data: btoa(text) });
  const NOTE = { name: "note.txt", mime: "text/plain" };
  /** jsdom's File has no `text()`. */
  const read = (file: File) =>
    new Promise((resolve) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.readAsText(file);
    });

  it("puts a file's parts together in the input and tells the page", async () => {
    files();
    expect(page(`<input type="file" id="f" aria-label="Photo">`)).toContain("takes a file");
    const input = get<HTMLInputElement>("f");
    const held = holds(input);
    const log = heard(input, ["input", "change"]);
    put("hello ");
    put("there");
    const args = { id: "u1", ref: ref("Photo"), files: [{ ...NOTE, size: 11 }] };
    expect(run("upload", args)).toEqual({ ok: true });
    const [file] = held();
    expect([file?.name, file?.type]).toEqual(["note.txt", "text/plain"]);
    expect(await read(file as File)).toBe("hello there");
    expect(log).toEqual(["input", "change"]);
    // The parts are used up: the same call again has nothing to put in.
    expect(run("upload", args)).toEqual({ error: "incomplete" });
  });

  it("finds the input a page's own button opens, without opening a window", () => {
    files();
    page(`<input type="file" id="f" hidden><button id="b">Attach</button>`);
    const input = get<HTMLInputElement>("f");
    const held = holds(input);
    get("b").addEventListener("click", () => input.click());
    put("x");
    expect(run("upload", { id: "u1", ref: ref("Attach"), files: [{ ...NOTE, size: 1 }] })).toEqual({
      ok: true,
    });
    expect(held()).toHaveLength(1);
  });

  it("refuses what an input does not take", () => {
    files();
    page(`<input type="file" id="f" aria-label="Photo"><button>Go</button>`);
    put("a");
    put("b", 1);
    const two = [
      { ...NOTE, size: 1 },
      { ...NOTE, size: 1 },
    ];
    expect(run("upload", { id: "u1", ref: ref("Photo"), files: two })).toEqual({
      error: "one_file",
    });
    put("a");
    expect(run("upload", { id: "u1", ref: ref("Go"), files: [{ ...NOTE, size: 1 }] })).toEqual({
      error: "no_file_input",
    });
    // Parts that were lost, as when the page loaded again.
    expect(run("upload", { id: "u2", ref: ref("Photo"), files: [{ ...NOTE, size: 1 }] })).toEqual({
      error: "incomplete",
    });
    expect(run("type", { ref: ref("Photo"), text: "C:\\x" })).toEqual({ error: "file_input" });
  });

  it("fits the shell's script limit with a full part of a file", () => {
    const data = "A".repeat((96 * 1024 * 4) / 3);
    expect(new Blob([pageCall("filePart", { id: "u1", file: 0, data })]).size).toBeLessThan(
      256 * 1024,
    );
  });
});

describe("waiting", () => {
  it("looks for a visible element, its text, or the page's", () => {
    page(`<p id="p">Saving  now</p><div style="display:none"><b class="ok">Saved</b></div>`);
    const met = (args: unknown) => run("check", args).met;
    expect(met({ selector: "#p" })).toBe(true);
    expect(met({ selector: ".ok" })).toBe(false);
    expect(met({ text: "Saving now" })).toBe(true);
    expect(met({ text: "Saved" })).toBe(false);
    expect(met({ selector: "#p", text: "Saved" })).toBe(false);
    (document.querySelector("div") as HTMLElement).style.display = "";
    expect(met({ selector: ".ok", text: "Saved" })).toBe(true);
    expect(run("check", { selector: "##" })).toEqual({ error: "bad_selector" });
    expect(run("check", {}).url).toBe(window.location.href);
  });

  it("does not take rein's own cover for the page's text", () => {
    page(`<p>Hello</p>`);
    run("lock", { on: true, label: "Claude Code is using this tab" });
    expect(run("check", { text: "using this tab" }).met).toBe(false);
    run("lock", { on: false });
  });
});

describe("an agent's script", () => {
  it("answers with what it returns", () => {
    document.body.innerHTML = `<h1 id="t">Hi</h1>`;
    expect(script("return document.title.length + 2")).toMatchObject({ ok: true, text: "2" });
    expect(script("return { a: [1, 'b'] }").text).toBe('{\n  "a": [\n    1,\n    "b"\n  ]\n}');
    expect(script("return document.querySelector('h1')").text).toBe("<h1> #t");
    expect(script("const x = 1; // nothing back").text).toBe("undefined");
    expect(script("return 'x'.repeat(40000)")).toMatchObject({ ok: true, truncated: true });
    expect(script("throw new Error('no')")).toEqual({ error: "threw", message: "no" });
    expect(script("return Promise.resolve(1)")).toEqual({ error: "promise" });
  });

  it("cannot reach cookies or storage, and leaves them to the page", () => {
    // biome-ignore lint/suspicious/noDocumentCookie: the page under test has a cookie to protect.
    document.cookie = "sid=hush";
    localStorage.setItem("token", "hush");
    const kept = localStorage;
    (window as unknown as { kept: Storage }).kept = kept;
    for (const body of [
      "return document.cookie",
      "return window['docu' + 'ment']['coo' + 'kie']",
      "return Object.getOwnPropertyDescriptor(Document.prototype, 'cookie').get.call(document)",
      "document.cookie = 'sid=mine'",
      "return localStorage.getItem('token')",
      "return sessionStorage.length",
      // A storage object the page kept for itself.
      "return kept.getItem('token')",
      "const f = document.createElement('iframe'); document.body.appendChild(f); return f.contentWindow.name",
      "return { toJSON() { return document.cookie } }",
    ]) {
      const answer = script(body);
      expect(JSON.stringify(answer), body).not.toContain("hush");
      expect(answer.error ?? answer.text, body).not.toBe("");
    }
    expect(script("return document.cookie")).toEqual({
      error: "threw",
      message: "rein keeps cookies and storage from scripts",
    });
    // The page itself goes on as before.
    expect(document.cookie).toBe("sid=hush");
    expect(localStorage.getItem("token")).toBe("hush");
    localStorage.clear();
    // biome-ignore lint/suspicious/noDocumentCookie: cleans up after the test.
    document.cookie = "sid=; expires=Thu, 01 Jan 1970 00:00:00 GMT";
  });

  it("runs nothing where the guard cannot be put up", () => {
    const before = Object.getOwnPropertyDescriptor(Document.prototype, "cookie");
    Object.defineProperty(document, "cookie", { value: "fixed", configurable: false });
    (window as unknown as { ran?: boolean }).ran = false;
    expect(script("window.ran = true; return 1")).toEqual({ error: "not_guarded" });
    expect((window as unknown as { ran?: boolean }).ran).toBe(false);
    expect(Object.getOwnPropertyDescriptor(Document.prototype, "cookie")).toEqual(before);
  });
});
