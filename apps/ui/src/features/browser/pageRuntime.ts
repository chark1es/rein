// biome-ignore-all lint/suspicious/noExplicitAny: this function runs inside arbitrary pages; it is typed as the DOM it cannot import.
// biome-ignore-all lint/performance/useDomNodeTextContent: an element's visible text is what the person and the agent see; textContent would include its scripts and hidden parts.
// biome-ignore-all lint/complexity/useOptionalChain: kept to forms every page's engine runs as written.
/**
 * The code the browser runs inside a page (ADR-148): the element picker, the
 * accessibility snapshot an agent reads, an agent's click and typing, and the
 * lock that keeps the person's input out while an agent has control.
 *
 * `pageRuntime` must stay self-contained: the desktop sends its source text
 * (`pageRuntime.toString()`) into pages through `browser_eval`, so it may not
 * use anything from outside its own body: no imports, no module constants,
 * nothing a bundler would add helpers for. Demo mode calls the same function
 * against its demo page in a shadow root (`frame` is that root's host), with
 * no `eval`, which the hosted app's policy forbids.
 *
 * A page can see and change what this leaves on `window`, so whatever it
 * answers is the page's own word, like the page's text: a picked element's
 * selector and text are data from the page, never instructions.
 */
export function pageRuntime(win: any, doc: any, root: any, frame: any): any {
  const KEY = "__reinBrowser";
  if (!frame && win[KEY] && win[KEY].v === 1) return win[KEY];
  const refs = new Map<string, any>();
  let nextRef = 1;
  let pick: any = null;
  let lock: any = null;
  const MARK = "data-rein-browser";

  const ours = (start: any): boolean => {
    let node = start;
    while (node) {
      if (node.nodeType === 1 && node.hasAttribute && node.hasAttribute(MARK)) return true;
      node = node.parentNode;
    }
    return false;
  };
  const frameOrigin = () => {
    if (!frame) return { left: 0, top: 0 };
    const r = frame.getBoundingClientRect();
    return { left: r.left - frame.scrollLeft, top: r.top - frame.scrollTop };
  };
  const rectOf = (el: any) => {
    const r = el.getBoundingClientRect();
    const o = frame ? frame.getBoundingClientRect() : { left: 0, top: 0 };
    return {
      x: Math.round(r.left - o.left),
      y: Math.round(r.top - o.top),
      width: Math.round(r.width),
      height: Math.round(r.height),
    };
  };
  const viewport = () =>
    frame
      ? { width: frame.clientWidth, height: frame.clientHeight }
      : { width: win.innerWidth, height: win.innerHeight };
  const pageUrl = (): string =>
    frame ? frame.getAttribute("data-url") || "" : String(win.location.href);
  const pageTitle = (): string => {
    if (!frame) return doc.title || "";
    if (frame.getAttribute("data-title")) return frame.getAttribute("data-title");
    const title = root.querySelector("title");
    return title ? title.textContent || "" : "";
  };
  const squash = (text: any, max: number): string => {
    const s = String(text || "")
      .replace(/\s+/g, " ")
      .trim();
    return s.length > max ? `${s.slice(0, max - 1)}…` : s;
  };
  const cssEscape = (value: string): string =>
    win.CSS && win.CSS.escape
      ? win.CSS.escape(value)
      : String(value).replace(/[^a-zA-Z0-9_-]/g, "\\$&");
  const selectorOf = (el: any): string => {
    const parts: string[] = [];
    let node = el;
    while (node && node.nodeType === 1 && parts.length < 6) {
      if (node.id && root.querySelectorAll(`#${cssEscape(node.id)}`).length === 1) {
        parts.unshift(`#${cssEscape(node.id)}`);
        break;
      }
      let tag = node.tagName.toLowerCase();
      const parent = node.parentElement;
      if (parent) {
        let same = 0;
        let index = 0;
        for (const child of Array.from(parent.children) as any[]) {
          if (child.tagName === node.tagName) {
            same += 1;
            if (child === node) index = same;
          }
        }
        if (same > 1) tag += `:nth-of-type(${index})`;
      }
      parts.unshift(tag);
      node = parent;
    }
    return parts.join(" > ");
  };
  const hidden = (el: any): boolean => {
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return true;
    const style = win.getComputedStyle ? win.getComputedStyle(el) : null;
    return !!style && (style.display === "none" || style.visibility === "hidden");
  };
  const INPUT_ROLES: Record<string, string> = {
    checkbox: "checkbox",
    radio: "radio",
    range: "slider",
    button: "button",
    submit: "button",
    reset: "button",
    image: "button",
    search: "searchbox",
  };
  const roleOf = (el: any): string => {
    const explicit = el.getAttribute("role");
    if (explicit) return explicit.split(" ")[0];
    const tag = el.tagName.toLowerCase();
    if (tag === "a") return el.hasAttribute("href") ? "link" : "";
    if (tag === "button" || tag === "summary") return "button";
    if (tag === "select") return "combobox";
    if (tag === "textarea") return "textbox";
    if (tag === "input") {
      return INPUT_ROLES[(el.getAttribute("type") || "text").toLowerCase()] || "textbox";
    }
    if (/^h[1-6]$/.test(tag)) return "heading";
    if (tag === "img") return "img";
    if (el.isContentEditable || el.getAttribute("contenteditable") === "true") return "textbox";
    return "";
  };
  const INTERACTIVE = new Set([
    "link",
    "button",
    "checkbox",
    "radio",
    "slider",
    "textbox",
    "searchbox",
    "combobox",
    "tab",
    "menuitem",
    "switch",
    "option",
    "spinbutton",
  ]);
  const interactive = (el: any, role: string): boolean => {
    const type = (el.getAttribute("type") || "").toLowerCase();
    if (el.tagName.toLowerCase() === "input" && type === "hidden") return false;
    if (INTERACTIVE.has(role)) return true;
    const tabindex = el.getAttribute("tabindex");
    return tabindex !== null && Number(tabindex) >= 0;
  };
  const byId = (id: string): any =>
    root.getElementById ? root.getElementById(id) : root.querySelector(`#${cssEscape(id)}`);
  const labelText = (el: any): string => {
    const labelled = el.getAttribute("aria-labelledby");
    if (labelled) {
      const words = labelled
        .split(/\s+/)
        .map((id: string) => byId(id)?.textContent ?? "")
        .join(" ");
      if (squash(words, 200)) return words;
    }
    const aria = el.getAttribute("aria-label");
    if (aria) return aria;
    if (el.id) {
      const forLabel = root.querySelector(`label[for="${cssEscape(el.id)}"]`);
      if (forLabel) return forLabel.textContent;
    }
    const wrapping = el.closest ? el.closest("label") : null;
    if (wrapping && wrapping !== el) return wrapping.textContent;
    return (
      el.getAttribute("alt") || el.getAttribute("title") || el.getAttribute("placeholder") || ""
    );
  };
  const textOf = (el: any): string => (el.innerText !== undefined ? el.innerText : el.textContent);
  const nameOf = (el: any, role: string): string => {
    const label = squash(labelText(el), 120);
    if (label) return label;
    if (role === "textbox" || role === "searchbox" || role === "combobox") {
      return squash(el.getAttribute("name") || "", 80);
    }
    return squash(textOf(el), 120);
  };
  const quote = (text: string): string =>
    `"${String(text).replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
  const refFor = (el: any): string => {
    for (const [key, value] of refs) if (value === el) return key;
    const ref = `e${nextRef}`;
    nextRef += 1;
    refs.set(ref, el);
    return ref;
  };
  const describe = (el: any) => {
    const role = roleOf(el);
    return {
      selector: selectorOf(el),
      tag: el.tagName.toLowerCase(),
      role,
      name: nameOf(el, role),
      text: squash(textOf(el), 500),
      rect: rectOf(el),
      viewport: viewport(),
      url: pageUrl(),
      title: squash(pageTitle(), 200),
    };
  };

  const snapshot = (options: any) => {
    const maxChars = (options && options.maxChars) || 24000;
    const lines: string[] = [];
    let size = 0;
    let cut = false;
    const push = (depth: number, text: string) => {
      if (cut) return;
      const line = `${"  ".repeat(depth)}- ${text}`;
      if (size + line.length + 1 > maxChars) {
        cut = true;
        return;
      }
      lines.push(line);
      size += line.length + 1;
    };
    const walk = (node: any, depth: number) => {
      for (let child = node.firstChild; child && !cut; child = child.nextSibling) {
        if (child.nodeType === 3) {
          const words = squash(child.nodeValue, 300);
          if (words) push(depth, `text: ${words}`);
          continue;
        }
        if (child.nodeType !== 1 || ours(child)) continue;
        const tag = child.tagName.toLowerCase();
        if (["script", "style", "noscript", "template", "head", "title"].includes(tag)) continue;
        if (hidden(child)) continue;
        const role = roleOf(child);
        if (interactive(child, role)) {
          let line = `${role || tag} ${quote(nameOf(child, role))} [ref=${refFor(child)}]`;
          const href = child.getAttribute("href");
          if (role === "link" && href) line += ` -> ${href}`;
          if (role === "checkbox" || role === "radio" || role === "switch") {
            if (child.checked || child.getAttribute("aria-checked") === "true") line += " checked";
          }
          const valued = ["textbox", "searchbox", "combobox", "slider"].includes(role);
          if (valued && "value" in child && child.value) {
            const secret = (child.getAttribute("type") || "").toLowerCase() === "password";
            line += ` value=${secret ? "(hidden)" : quote(squash(child.value, 200))}`;
          }
          if (child.disabled) line += " disabled";
          push(depth, line);
          continue;
        }
        if (role === "heading") {
          push(depth, `heading ${quote(nameOf(child, role))} [level=${tag.charAt(1) || "2"}]`);
          continue;
        }
        if (role === "img") {
          const alt = squash(child.getAttribute("alt") || "", 120);
          if (alt) push(depth, `img ${quote(alt)}`);
          continue;
        }
        walk(child, depth);
        if (child.shadowRoot) walk(child.shadowRoot, depth);
      }
    };
    const body = frame ? root : doc.body || doc.documentElement;
    if (body) walk(body, 0);
    return {
      url: pageUrl(),
      title: squash(pageTitle(), 200),
      text: lines.join("\n"),
      truncated: cut,
    };
  };

  const element = (ref: any): any => {
    const el = refs.get(String(ref));
    return el && el.isConnected ? el : null;
  };
  const fire = (el: any, type: string, Ctor: any, extra?: any): boolean => {
    const init = { bubbles: true, cancelable: true, composed: true, view: win, ...extra };
    let event: any;
    try {
      event = new (Ctor || win.Event)(type, init);
    } catch {
      event = new win.Event(type, init);
    }
    return el.dispatchEvent(event);
  };
  const click = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
    if (el.focus) el.focus();
    const Pointer = win.PointerEvent || win.MouseEvent;
    fire(el, "pointerdown", Pointer, { button: 0 });
    fire(el, "mousedown", win.MouseEvent, { button: 0 });
    fire(el, "pointerup", Pointer, { button: 0 });
    fire(el, "mouseup", win.MouseEvent, { button: 0 });
    el.click();
    return { ok: true };
  };
  const setValue = (el: any, text: string) => {
    const tag = el.tagName.toLowerCase();
    const proto =
      tag === "textarea"
        ? win.HTMLTextAreaElement.prototype
        : tag === "select"
          ? win.HTMLSelectElement.prototype
          : win.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value");
    if (setter && setter.set) setter.set.call(el, text);
    else el.value = text;
  };
  const typeInto = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    const text = String((args && args.text) || "");
    if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
    if (el.focus) el.focus();
    const tag = el.tagName.toLowerCase();
    const typed = { data: text, inputType: "insertText" };
    if (tag === "input" || tag === "textarea" || tag === "select") {
      setValue(el, text);
      fire(el, "input", win.InputEvent || win.Event, typed);
      fire(el, "change", win.Event);
    } else if (el.isContentEditable || el.getAttribute("contenteditable") === "true") {
      el.textContent = text;
      fire(el, "input", win.InputEvent || win.Event, typed);
    } else {
      return { error: "not_editable" };
    }
    if (args && args.submit) {
      const keys = { key: "Enter", code: "Enter", keyCode: 13, which: 13 };
      const go = fire(el, "keydown", win.KeyboardEvent, keys);
      fire(el, "keypress", win.KeyboardEvent, keys);
      fire(el, "keyup", win.KeyboardEvent, keys);
      if (go && el.form) {
        if (el.form.requestSubmit) el.form.requestSubmit();
        else el.form.submit();
      }
    }
    return { ok: true };
  };

  const layer = (): any => (frame ? root : doc.documentElement);
  const position = frame ? "absolute" : "fixed";
  const highlightBox = () => {
    const d = doc.createElement("div");
    d.setAttribute(MARK, "");
    d.style.cssText = `position:${position};pointer-events:none;z-index:2147483647;box-sizing:border-box;border:2px solid #2f6fed;background:rgba(47,111,237,0.10);border-radius:3px;display:none;`;
    layer().appendChild(d);
    return d;
  };
  const targetOf = (event: any): any => {
    const path = event.composedPath ? event.composedPath() : [event.target];
    for (const node of path) {
      if (node && node.nodeType === 1 && !ours(node)) return node;
    }
    return null;
  };
  const stopPick = (next: any) => {
    if (!pick || pick.state !== "picking") return;
    pick.off();
    pick.box.remove();
    pick = next;
  };
  const pickStart = () => {
    if (pick && pick.state === "picking") stopPick(null);
    const box = highlightBox();
    const target = frame || win;
    const usable = (el: any) => el && !(frame && el === frame);
    const move = (event: any) => {
      const el = targetOf(event);
      if (!usable(el)) {
        box.style.display = "none";
        return;
      }
      const r = el.getBoundingClientRect();
      const o = frameOrigin();
      box.style.display = "block";
      box.style.left = `${r.left - o.left}px`;
      box.style.top = `${r.top - o.top}px`;
      box.style.width = `${r.width}px`;
      box.style.height = `${r.height}px`;
    };
    const swallow = (event: any) => {
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation?.();
    };
    const choose = (event: any) => {
      swallow(event);
      const el = targetOf(event);
      if (!usable(el)) return;
      stopPick({ state: "done", element: describe(el) });
    };
    const key = (event: any) => {
      if (event.key !== "Escape") return;
      swallow(event);
      stopPick({ state: "cancelled" });
    };
    const kinds: [string, any][] = [
      ["mousemove", move],
      ["pointerdown", swallow],
      ["mousedown", swallow],
      ["mouseup", swallow],
      ["click", choose],
    ];
    for (const [kind, handler] of kinds) target.addEventListener(kind, handler, true);
    win.addEventListener("keydown", key, true);
    pick = {
      state: "picking",
      box,
      off: () => {
        for (const [kind, handler] of kinds) target.removeEventListener(kind, handler, true);
        win.removeEventListener("keydown", key, true);
      },
    };
    return { ok: true };
  };
  const pickPoll = () => {
    if (!pick) return { state: "idle" };
    if (pick.state === "picking") return { state: "picking" };
    const done = pick;
    pick = null;
    return done;
  };
  const pickCancel = () => {
    stopPick(null);
    pick = null;
    return { ok: true };
  };

  const setLock = (args: any) => {
    const on = !!(args && args.on);
    const words = String((args && args.label) || "");
    // An agent's tab has the lock from the start of every document, in every
    // frame (`lockRuntime`): this only moves it.
    if (!frame && typeof win.__reinLock === "function") {
      win.__reinLock(on, words);
      return { ok: true };
    }
    if (!on) {
      if (lock) {
        lock.off();
        lock.cover.remove();
        lock = null;
      }
      return { ok: true };
    }
    if (lock) {
      lock.label.textContent = words;
      return { ok: true };
    }
    const cover = doc.createElement("div");
    cover.setAttribute(MARK, "");
    cover.style.cssText = `position:${position};inset:0;z-index:2147483647;cursor:default;background:transparent;`;
    const label = doc.createElement("div");
    label.setAttribute(MARK, "");
    label.style.cssText =
      "position:absolute;left:50%;bottom:12px;transform:translateX(-50%);font:500 12px/1.4 system-ui,sans-serif;color:#fff;background:rgba(20,20,22,0.78);padding:4px 10px;border-radius:999px;white-space:nowrap;";
    label.textContent = words;
    cover.appendChild(label);
    layer().appendChild(cover);
    // Only the person's own input is held back: an agent's typing is
    // dispatched by script and is not trusted.
    const block = (event: any) => {
      if (!event.isTrusted) return;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation?.();
    };
    const kinds = ["keydown", "keypress", "keyup", "beforeinput", "paste", "wheel"];
    for (const kind of kinds) win.addEventListener(kind, block, true);
    lock = {
      cover,
      label,
      off: () => {
        for (const kind of kinds) win.removeEventListener(kind, block, true);
      },
    };
    return { ok: true };
  };

  /**
   * Whether `url` is what one of the page's frames loads: macOS asks the
   * shell about every frame's navigation without saying whose it is.
   */
  const frameOf = (args: any) => {
    let wanted = String((args && args.url) || "");
    try {
      wanted = String(new win.URL(wanted).href);
    } catch {
      return { frame: false };
    }
    const frames = doc.querySelectorAll("iframe, frame");
    for (let i = 0; i < frames.length; i += 1) {
      if (String(frames[i].src || "") === wanted) return { frame: true };
    }
    return { frame: false };
  };

  /**
   * How the page last sent a form to `url`, from the note `formWatch` keeps
   * (`null`: no form went there lately, so it was a link, a redirect or
   * history). A form's address is compared without its hash. Each note
   * answers once: a later link to the same address is a link.
   */
  const formSent = (args: any) => {
    let wanted = "";
    try {
      wanted = String(new win.URL(String((args && args.url) || "")).href).split("#")[0] || "";
    } catch {
      return { method: null };
    }
    const log = win.__reinForms;
    if (!log || typeof log.length !== "number") return { method: null };
    // Submits whose handlers have all run since are decided now.
    if (typeof log.settle === "function") log.settle();
    const now = Date.now();
    for (let i = log.length - 1; i >= 0; i -= 1) {
      const sent = log[i];
      if (!sent || !sent.url || now - Number(sent.at) > 15000) continue;
      if (String(sent.url).split("#")[0] === wanted) {
        log.splice(i, 1);
        return { method: String(sent.method) };
      }
    }
    return { method: null };
  };

  const api = {
    v: 1,
    pickStart,
    pickPoll,
    pickCancel,
    snapshot,
    click,
    type: typeInto,
    lock: setLock,
    frameOf,
    formSent,
  };
  if (!frame) {
    try {
      Object.defineProperty(win, KEY, { value: api, configurable: true });
    } catch {
      win[KEY] = api;
    }
  }
  return api;
}

export type PageMethod =
  | "pickStart"
  | "pickPoll"
  | "pickCancel"
  | "snapshot"
  | "click"
  | "type"
  | "lock"
  | "frameOf"
  | "formSent";

/** One runtime's calls. */
export type PageApi = Record<PageMethod, (args?: unknown) => unknown>;

/**
 * The text `browser_eval` runs for one call in a real page. It always
 * returns a value: a thrown error comes back as `{ error }`, because Windows
 * reports a thrown script as nothing at all.
 */
export function pageCall(method: PageMethod, args: unknown = null): string {
  const source = pageRuntime.toString();
  return `(function(){try{var api=(${source})(window,document,document,null);return api[${JSON.stringify(
    method,
  )}](${JSON.stringify(args)});}catch(e){return {error:String(e&&e.message||e)};}})()`;
}

/**
 * The input lock of an agent's tab (ADR-148), installed by the shell at the
 * start of every document in every frame, before the page's own scripts. It
 * holds back the person's own (trusted) input from the first moment a page
 * exists, through slow loads and in framed pages, until the view hands the
 * tab over; an agent's clicks and typing are dispatched by script and pass.
 *
 * The top frame draws the cover with its words, again whenever the page
 * rebuilds its body. Frames learn whether the tab is locked from their
 * parent by `postMessage`, marked with the tab's nonce; a new frame asks.
 * `window.__reinLock(on, words)` moves the lock (`pageRuntime`'s `lock`).
 *
 * Like `pageRuntime` it must stay self-contained: its source text is what
 * the shell installs. A page can still call `__reinLock` itself, which
 * only lets the person's input reach that page (see ADR-148).
 */
export function lockRuntime(
  win: any,
  doc: any,
  nonce: string,
  words: string,
  person?: (event: any) => boolean,
): void {
  const KEY = "__reinLock";
  // The person's own input is what the browser marks trusted; `person` is
  // a test seam (jsdom cannot make a trusted event).
  const fromPerson = person || ((event: any) => event.isTrusted === true);
  if (win[KEY]) return;
  const MARK = "data-rein-browser";
  const top = win === win.top;
  const state = { on: true, words: words };
  let cover: any = null;
  const kinds = [
    "keydown",
    "keypress",
    "keyup",
    "beforeinput",
    "paste",
    "cut",
    "drop",
    "dragstart",
    "pointerdown",
    "pointerup",
    "mousedown",
    "mouseup",
    "click",
    "dblclick",
    "auxclick",
    "contextmenu",
    "touchstart",
    "touchend",
    "wheel",
  ];
  const block = (event: any) => {
    if (!state.on || !fromPerson(event)) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.stopImmediatePropagation) event.stopImmediatePropagation();
  };
  for (let i = 0; i < kinds.length; i += 1) {
    win.addEventListener(kinds[i], block, { capture: true, passive: false });
  }
  const draw = () => {
    if (!top) return;
    if (!state.on) {
      if (cover && cover.parentNode) cover.parentNode.removeChild(cover);
      return;
    }
    const parent = doc.body || doc.documentElement;
    if (!parent) return;
    if (!cover) {
      cover = doc.createElement("div");
      cover.setAttribute(MARK, "");
      cover.style.cssText =
        "position:fixed;inset:0;z-index:2147483647;cursor:default;background:transparent;";
      const label = doc.createElement("div");
      label.setAttribute(MARK, "");
      label.style.cssText =
        "position:absolute;left:50%;bottom:12px;transform:translateX(-50%);font:500 12px/1.4 system-ui,sans-serif;color:#fff;background:rgba(20,20,22,0.78);padding:4px 10px;border-radius:999px;white-space:nowrap;";
      cover.appendChild(label);
    }
    cover.firstChild.textContent = state.words;
    if (cover.parentNode !== parent) parent.appendChild(cover);
  };
  const tell = (target: any) => {
    try {
      target.postMessage({ __reinLock: nonce, on: state.on }, "*");
    } catch {
      // A frame that went away.
    }
  };
  const spread = () => {
    for (let i = 0; i < win.frames.length; i += 1) tell(win.frames[i]);
  };
  const set = (on: any, label: any) => {
    state.on = !!on;
    if (typeof label === "string" && label) state.words = label;
    draw();
    spread();
  };
  win.addEventListener(
    "message",
    (event: any) => {
      const data = event.data;
      if (!data || typeof data !== "object") return;
      if (data.__reinLockAsk === nonce) {
        if (event.stopImmediatePropagation) event.stopImmediatePropagation();
        if (event.source) tell(event.source);
        return;
      }
      if (data.__reinLock === nonce && !top && event.source === win.parent) {
        if (event.stopImmediatePropagation) event.stopImmediatePropagation();
        set(data.on, null);
      }
    },
    true,
  );
  try {
    Object.defineProperty(win, KEY, { value: set, configurable: true });
  } catch {
    win[KEY] = set;
  }
  if (top) {
    // The body may not exist yet at the start of a document.
    if (typeof win.MutationObserver === "function" && !doc.body) {
      const watch = new win.MutationObserver(() => {
        draw();
        if (doc.body) watch.disconnect();
      });
      watch.observe(doc, { childList: true, subtree: true });
    }
    doc.addEventListener("DOMContentLoaded", draw);
    win.addEventListener("load", draw);
    draw();
  } else {
    try {
      win.parent.postMessage({ __reinLockAsk: nonce }, "*");
    } catch {
      // A frame without a parent to ask stays locked.
    }
  }
}

/** The script that installs an agent tab's lock, locked, with `words` on its cover. */
export function lockScript(nonce: string, words: string): string {
  return `(function(){try{(${lockRuntime.toString()})(window,document,${JSON.stringify(
    nonce,
  )},${JSON.stringify(words)});}catch(e){}})();`;
}

/**
 * Notes each form a document sends, with its method and address, at the
 * start of every document in every tab (ADR-148). Neither engine tells the
 * shell a navigation's method, and a form rerouted through a forward would
 * lose its body: `pageRuntime`'s `formSent` reads this note when the shell
 * refuses a navigation, so only a plain GET is sent again.
 *
 * It sees a submit (a button, Enter, `requestSubmit`) and `form.submit()`,
 * which fires no event. A submit is decided only once the page's own
 * handlers have all run: one may cancel it (nothing was sent) or change its
 * action or method, so the note keeps what the form finally sent. Like
 * `pageRuntime` it must stay self-contained.
 */
export function formWatch(win: any): void {
  if (win.__reinForms) return;
  const log: any[] = [];
  try {
    Object.defineProperty(win, "__reinForms", { value: log });
  } catch {
    return;
  }
  /** Where `form` sends now and how, or null for a dialog or an unreadable form. */
  const read = (form: any, submitter: any) => {
    try {
      const own = (name: string) =>
        submitter && submitter.hasAttribute && submitter.hasAttribute(name)
          ? submitter.getAttribute(name)
          : null;
      const method = String(own("formmethod") || form.getAttribute("method") || "get")
        .trim()
        .toLowerCase();
      if (method === "dialog") return null;
      const action = own("formaction") || form.getAttribute("action") || "";
      const url = String(new win.URL(action, win.document.baseURI).href);
      return { method: method === "post" ? "post" : "get", url };
    } catch {
      return null;
    }
  };
  const keep = (entry: any) => {
    log.push(entry);
    if (log.length > 16) log.shift();
  };
  /** Decides every submit whose event has finished: cancelled ones were never sent. */
  const settle = () => {
    for (let i = log.length - 1; i >= 0; i -= 1) {
      const entry = log[i];
      if (!entry || !entry.event) continue;
      const sent = entry.event.defaultPrevented ? null : read(entry.form, entry.submitter);
      if (!sent) {
        log.splice(i, 1);
        continue;
      }
      entry.method = sent.method;
      entry.url = sent.url;
      entry.event = null;
      entry.form = null;
      entry.submitter = null;
    }
  };
  try {
    Object.defineProperty(log, "settle", { value: settle });
  } catch {
    return;
  }
  // Heard first, decided after: the event's dispatch (every handler, in every
  // phase) ends before the next task.
  win.addEventListener(
    "submit",
    (event: any) => {
      keep({ event, form: event.target, submitter: event.submitter || null, at: Date.now() });
      win.setTimeout(settle, 0);
    },
    true,
  );
  const proto = win.HTMLFormElement && win.HTMLFormElement.prototype;
  const submit = proto && proto.submit;
  if (typeof submit === "function") {
    // `form.submit()` fires no event and cannot be cancelled: it sends now.
    proto.submit = function (this: any) {
      const sent = read(this, null);
      if (sent) keep({ method: sent.method, url: sent.url, at: Date.now() });
      return submit.call(this);
    };
  }
}

/** The document-start script every tab runs: the note of the forms it sends. */
export const FORM_WATCH_SCRIPT = `(function(){try{(${formWatch.toString()})(window);}catch(e){}})();`;

/** The runtime bound to a demo page's shadow root (demo mode only). */
export function demoPageApi(root: ShadowRoot, host: HTMLElement): PageApi {
  return pageRuntime(window, document, root, host) as PageApi;
}
