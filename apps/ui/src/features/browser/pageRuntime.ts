// biome-ignore-all lint/suspicious/noExplicitAny: this function runs inside arbitrary pages; it is typed as the DOM it cannot import.
// biome-ignore-all lint/performance/useDomNodeTextContent: an element's visible text is what the person and the agent see; textContent would include its scripts and hidden parts.
// biome-ignore-all lint/complexity/useOptionalChain: kept to forms every page's engine runs as written.
/**
 * The code the browser runs inside a page (ADR-148): the element picker, the
 * accessibility snapshot an agent reads, what an agent does to the page
 * (clicks, typing, keys, hovers, drags, choices, scrolling, uploads, scripts;
 * ADR-275, ADR-259), and the lock that keeps the person's input out while an
 * agent has control.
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
  if (!frame && win[KEY] && win[KEY].v === 2) return win[KEY];
  const refs = new Map<string, any>();
  let nextRef = 1;
  let pick: any = null;
  let lock: any = null;
  /** The runtime is editing a rich text field itself (`editCommand`). */
  let inserting = false;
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
    file: "button",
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

  const tagOf = (el: any): string => (el && el.tagName ? el.tagName.toLowerCase() : "");
  /** A rich text field. */
  const editable = (el: any): boolean =>
    !!el &&
    (el.isContentEditable === true ||
      (!!el.getAttribute && el.getAttribute("contenteditable") === "true"));
  /** Disabled by itself or by the fieldset around it. */
  const isDisabled = (el: any): boolean => !!el.disabled || (el.matches && el.matches(":disabled"));
  /** What a list's option reads as. */
  const optionName = (option: any): string => squash(option.label || option.textContent, 80);
  /** A list's options that can be chosen, by the names the person sees. */
  const optionNames = (el: any): string[] => {
    const names: string[] = [];
    for (let i = 0; i < el.options.length && names.length < 20; i += 1) {
      if (!isDisabled(el.options[i])) names.push(optionName(el.options[i]));
    }
    return names;
  };
  /** The last errors `errorWatch` noted, oldest first: the page's own words. */
  const pageErrors = (): string[] => {
    const log = frame ? null : win.__reinErrors;
    const words: string[] = [];
    if (!log || typeof log.length !== "number") return words;
    for (let i = Math.max(0, log.length - 50); i < log.length; i += 1) {
      const entry = log[i];
      if (!entry) continue;
      const times = Number(entry.times) > 1 ? ` (${Number(entry.times)} times)` : "";
      words.push(`${squash(entry.kind, 20)}: ${squash(entry.text, 300)}${times}`);
    }
    return words;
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
          if (tag === "select") {
            const chosen = child.options[child.selectedIndex];
            if (chosen) line += ` value=${quote(optionName(chosen))}`;
            const all = Array.from(child.options) as any[];
            const names = all.slice(0, 30).map((option) => {
              const name = quote(optionName(option));
              return isDisabled(option) ? `${name} disabled` : name;
            });
            const more = all.length > 30 ? `, and ${all.length - 30} more` : "";
            // i18n-ignore-next-line: a list for the agent, in the page's own words
            line += ` options=[${names.join(", ")}${more}]`;
          } else if (valued && "value" in child && child.value) {
            const secret = (child.getAttribute("type") || "").toLowerCase() === "password";
            line += ` value=${secret ? "(hidden)" : quote(squash(child.value, 200))}`;
          }
          if (isFileInput(child)) line += child.multiple ? " takes files" : " takes a file";
          if (isDisabled(child)) line += " disabled";
          else if (child.readOnly) line += " read-only";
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
      errors: pageErrors(),
    };
  };

  /**
   * Whether `reads` holds for what the page shows, without its hidden parts
   * and the lock's words: the page's own text, or that of a shadow root in it.
   */
  const pageReads = (reads: (text: string) => boolean): boolean => {
    const textIn = (parent: any): string => {
      let own = "";
      for (let node = parent.firstChild; node; node = node.nextSibling) {
        if (node.nodeType === 3) own += node.nodeValue;
        if (node.nodeType !== 1 || ours(node) || hidden(node)) continue;
        if (["script", "style", "noscript", "template"].includes(tagOf(node))) continue;
        own += ` ${textOf(node)} `;
      }
      return own;
    };
    const body = frame ? root : doc.body;
    if (!body || (!frame && hidden(body))) return false;
    if (reads(textIn(body))) return true;
    // An element's text leaves out what is in its shadow root.
    const inShadows = (parent: any): boolean => {
      const all = parent.querySelectorAll("*");
      for (let i = 0; i < all.length; i += 1) {
        const inner = all[i].shadowRoot;
        if (inner && !hidden(all[i]) && (reads(textIn(inner)) || inShadows(inner))) return true;
      }
      return false;
    };
    return inShadows(body);
  };
  /** Whether the page shows `text`, whatever its case and line breaks. */
  const hasText = (args: any) => {
    const wanted = squash(args && args.text, 1000).toLowerCase();
    const reads = (text: string) => text.replace(/\s+/g, " ").toLowerCase().includes(wanted);
    return { found: !!wanted && pageReads(reads) };
  };

  const element = (ref: any): any => {
    const el = refs.get(String(ref));
    return el && el.isConnected ? el : null;
  };
  const fire = (el: any, type: string, Ctor: any, extra?: any): boolean => {
    const init = { bubbles: true, cancelable: true, composed: true, ...extra };
    let event: any = null;
    // Some engines take no `view`; without it the event still says the rest.
    for (const more of [{ view: win }, {}]) {
      if (event) break;
      try {
        event = new (Ctor || win.Event)(type, { ...init, ...more });
      } catch {
        // Tried again without it, then as a plain event.
      }
    }
    return el.dispatchEvent(event || new win.Event(type, init));
  };
  const MODIFIERS: Record<string, string> = {
    alt: "altKey",
    control: "ctrlKey",
    meta: "metaKey",
    shift: "shiftKey",
  };
  const heldKeys = (list: any): any => {
    const held: any = { altKey: false, ctrlKey: false, metaKey: false, shiftKey: false };
    for (const name of Array.isArray(list) ? list : []) {
      if (MODIFIERS[name]) held[MODIFIERS[name] as string] = true;
    }
    return held;
  };
  const isFileInput = (el: any): boolean =>
    !!el &&
    el.nodeType === 1 &&
    el.tagName.toLowerCase() === "input" &&
    (el.getAttribute("type") || "").toLowerCase() === "file";
  /**
   * Keeps the page's file inputs from opening the desktop's own file window
   * until `off`, and notes the one that would have: an agent has no window to
   * choose in, so a picker it opened would only sit in front of the person.
   */
  const watchPicker = () => {
    const seen: any = { input: null };
    const undo: any[] = [];
    const proto = win.HTMLInputElement && win.HTMLInputElement.prototype;
    for (const name of proto ? ["click", "showPicker"] : []) {
      const original = proto[name];
      if (typeof original !== "function") continue;
      const before = Object.getOwnPropertyDescriptor(proto, name);
      try {
        Object.defineProperty(proto, name, {
          configurable: true,
          writable: true,
          value: function (this: any) {
            if (isFileInput(this)) {
              seen.input = this;
              return undefined;
            }
            // biome-ignore lint/complexity/noArguments: the page's own arguments pass through as they came.
            return original.apply(this, arguments);
          },
        });
        undo.push(() => {
          if (before) Object.defineProperty(proto, name, before);
          else delete proto[name];
        });
      } catch {
        // A page that froze its prototypes keeps them.
      }
    }
    const stop = (event: any) => {
      const path = event.composedPath ? event.composedPath() : [event.target];
      if (!isFileInput(path[0])) return;
      seen.input = path[0];
      event.preventDefault();
    };
    win.addEventListener("click", stop, true);
    seen.off = () => {
      win.removeEventListener("click", stop, true);
      for (const back of undo) back();
    };
    return seen;
  };
  const centerOf = (el: any) => {
    const r = el.getBoundingClientRect();
    return { clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 };
  };
  const pointerInit = (extra: any) => ({
    pointerId: 1,
    pointerType: "mouse",
    isPrimary: true,
    ...extra,
  });
  const pointAt = (el: any, kind: string, extra: any): boolean =>
    fire(el, `pointer${kind}`, win.PointerEvent || win.MouseEvent, pointerInit(extra));
  const mouseAt = (el: any, kind: string, extra: any): boolean =>
    fire(el, `mouse${kind}`, win.MouseEvent, extra);

  // Hovering. A script's events never match `:hover`, so the rules the page
  // has for it are copied onto an attribute that the hovered element and its
  // ancestors carry meanwhile.
  const HOVER = "data-rein-hover";
  let hovered: any = null;
  let hoverSheet: any = null;
  const parentOf = (el: any): any => el.parentElement || (el.parentNode && el.parentNode.host);
  const lineOf = (el: any): any[] => {
    const line: any[] = [];
    for (let node = el; node && node.nodeType === 1; node = parentOf(node)) line.push(node);
    return line;
  };
  const hoverRules = (): string[] => {
    const out: string[] = [];
    let left = 20000;
    const read = (rules: any, parent: string | null) => {
      for (let i = 0; i < rules.length && left > 0; i += 1) {
        left -= 1;
        const rule = rules[i];
        if (typeof rule.selectorText === "string") {
          const own = rule.selectorText;
          const full = !parent
            ? own
            : own.indexOf("&") >= 0
              ? own.replace(/&/g, `:is(${parent})`)
              : `:is(${parent}) ${own}`;
          if (full.indexOf(":hover") >= 0 && rule.style && rule.style.cssText) {
            out.push(`${full.replace(/:hover\b/g, `[${HOVER}]`)}{${rule.style.cssText}}`);
          }
          if (rule.cssRules && rule.cssRules.length) read(rule.cssRules, full);
          continue;
        }
        if (rule.styleSheet) {
          readSheet(rule.styleSheet);
          continue;
        }
        if (!rule.cssRules) continue;
        if (rule.media && win.matchMedia && !win.matchMedia(rule.media.mediaText).matches) continue;
        read(rule.cssRules, parent);
      }
    };
    const readSheet = (sheet: any) => {
      try {
        if (!sheet.disabled && sheet.cssRules) read(sheet.cssRules, null);
      } catch {
        // Another site's stylesheet: the page may not read it either.
      }
    };
    const sheets = [
      ...Array.from((frame ? root : doc).styleSheets || []),
      ...Array.from((frame ? root : doc).adoptedStyleSheets || []),
    ] as any[];
    for (const sheet of sheets) if (sheet !== hoverSheet) readSheet(sheet);
    return out;
  };
  const styleHover = (on: boolean) => {
    const home = frame ? root : doc;
    if (hoverSheet) {
      if (hoverSheet.remove) hoverSheet.remove();
      else {
        home.adoptedStyleSheets = Array.from(home.adoptedStyleSheets).filter(
          (sheet: any) => sheet !== hoverSheet,
        );
      }
      hoverSheet = null;
    }
    if (!on) return;
    const rules = hoverRules();
    if (!rules.length) return;
    // A sheet made by script is not held back by a page's style policy.
    if (home.adoptedStyleSheets && typeof win.CSSStyleSheet === "function") {
      try {
        const sheet = new win.CSSStyleSheet();
        for (const rule of rules) {
          try {
            sheet.insertRule(rule, sheet.cssRules.length);
          } catch {
            // A selector this engine does not take on its own.
          }
        }
        home.adoptedStyleSheets = [...Array.from(home.adoptedStyleSheets), sheet];
        hoverSheet = sheet;
        return;
      } catch {
        // An engine without constructed sheets.
      }
    }
    const style = doc.createElement("style");
    style.setAttribute(MARK, "");
    style.textContent = rules.join("\n");
    (frame ? root : doc.head || doc.documentElement).appendChild(style);
    hoverSheet = style;
  };
  const moveHover = (el: any) => {
    const before = hovered && hovered.isConnected ? hovered : null;
    const from = before ? lineOf(before) : [];
    const to = el ? lineOf(el) : [];
    if (before && before !== el) {
      const out = { ...centerOf(before), relatedTarget: el };
      pointAt(before, "out", out);
      mouseAt(before, "out", out);
      for (const node of from) {
        if (to.indexOf(node) >= 0) continue;
        pointAt(node, "leave", { ...out, bubbles: false, cancelable: false });
        mouseAt(node, "leave", { ...out, bubbles: false, cancelable: false });
      }
    }
    for (const node of from) if (to.indexOf(node) < 0) node.removeAttribute(HOVER);
    hovered = el;
    for (const node of to) node.setAttribute(HOVER, "");
    styleHover(!!el);
    if (!el) return;
    const at = { ...centerOf(el), relatedTarget: before };
    if (before !== el) {
      pointAt(el, "over", at);
      mouseAt(el, "over", at);
      for (const node of to.slice().reverse()) {
        if (from.indexOf(node) >= 0) continue;
        pointAt(node, "enter", { ...at, bubbles: false, cancelable: false });
        mouseAt(node, "enter", { ...at, bubbles: false, cancelable: false });
      }
    }
    pointAt(el, "move", at);
    mouseAt(el, "move", at);
  };
  const hover = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
    moveHover(el);
    return { ok: true };
  };

  const click = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    if (isDisabled(el)) return { error: "disabled" };
    const button = args.button === "right" ? 2 : args.button === "middle" ? 1 : 0;
    const buttons = button === 2 ? 2 : button === 1 ? 4 : 1;
    const count = Math.min(3, Math.max(1, Number(args.count) || 1));
    const held = heldKeys(args.modifiers);
    const plain = !held.altKey && !held.ctrlKey && !held.metaKey && !held.shiftKey;
    if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
    // A pointer that hovers somewhere goes where it clicks.
    if (hovered && hovered !== el) moveHover(el);
    if (el.focus) el.focus();
    const picker = watchPicker();
    try {
      for (let i = 1; i <= count; i += 1) {
        const at = { ...centerOf(el), ...held, button, detail: i };
        pointAt(el, "down", { ...at, buttons, detail: 0 });
        mouseAt(el, "down", { ...at, buttons });
        pointAt(el, "up", { ...at, buttons: 0, detail: 0 });
        mouseAt(el, "up", { ...at, buttons: 0 });
        if (button === 0) {
          if (plain && count === 1) el.click();
          else fire(el, "click", win.MouseEvent, at);
          if (i === 2) fire(el, "dblclick", win.MouseEvent, at);
        } else {
          fire(el, "auxclick", win.PointerEvent || win.MouseEvent, at);
          if (button === 2) fire(el, "contextmenu", win.PointerEvent || win.MouseEvent, at);
        }
      }
      if (count === 3 && el.select) el.select();
    } finally {
      picker.off();
    }
    return picker.input ? { ok: true, picker: true } : { ok: true };
  };
  const setValue = (el: any, text: string) => {
    const proto =
      tagOf(el) === "textarea" ? win.HTMLTextAreaElement.prototype : win.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value");
    if (setter && setter.set) setter.set.call(el, text);
    else el.value = text;
  };
  /** Inputs that hold no typed text: they are clicked, or not an agent's to set. */
  const UNTYPED = ["checkbox", "radio", "button", "submit", "reset", "image", "hidden"];
  /** Whether a field that takes only some values (a number, a date) took `text`. */
  const took = (el: any, text: string): boolean => {
    if (!text) return true;
    const type = (el.getAttribute("type") || "").toLowerCase();
    if (type !== "range" && type !== "color") return el.value !== "";
    return (
      el.value.toLowerCase() === text.trim().toLowerCase() ||
      (type === "range" && Number(el.value) === Number(text))
    );
  };
  /** The option `text` names: by value, then by its name as shown. */
  const optionFor = (el: any, text: string): number => {
    const same = [
      (option: any) => option.value === text,
      (option: any) => (option.label || option.textContent) === text,
      (option: any) => optionName(option) === squash(text, 80),
    ];
    for (const matches of same) {
      for (let i = 0; i < el.options.length; i += 1) {
        if (!isDisabled(el.options[i]) && matches(el.options[i])) return i;
      }
    }
    return -1;
  };
  /** Runs one of the engine's editing commands. False when it did not do it. */
  const editCommand = (name: string, text: string): boolean => {
    if (typeof doc.execCommand !== "function") return false;
    // The engine marks what this fires as trusted: the agent's own typing
    // must pass the lock that holds back the person's.
    const held = frame ? null : win.__reinLock;
    inserting = true;
    if (typeof held === "function") held.inserting = true;
    try {
      return doc.execCommand(name, false, text);
    } catch {
      return false;
    } finally {
      inserting = false;
      if (typeof held === "function") held.inserting = false;
    }
  };
  /**
   * Replaces a rich text field's text the way typing would, so an editor
   * that keeps its own model (ProseMirror, Lexical) hears of it. False when
   * the engine did not do it.
   */
  const insertText = (el: any, text: string): boolean => {
    const selection = win.getSelection ? win.getSelection() : null;
    if (!selection || typeof doc.execCommand !== "function") return false;
    const range = doc.createRange();
    range.selectNodeContents(el);
    selection.removeAllRanges();
    selection.addRange(range);
    return editCommand(text ? "insertText" : "delete", text);
  };
  // Keys. A script's key events reach the page's handlers but do nothing by
  // themselves, so what the browser would do next is done here.
  const KEY_CODES: Record<string, number> = {
    Backspace: 8,
    Tab: 9,
    Enter: 13,
    Escape: 27,
    " ": 32,
    PageUp: 33,
    PageDown: 34,
    End: 35,
    Home: 36,
    ArrowLeft: 37,
    ArrowUp: 38,
    ArrowRight: 39,
    ArrowDown: 40,
    Insert: 45,
    Delete: 46,
  };
  /** What a key's events say, with the modifiers `held`. */
  const keyInit = (key: string, held: any) => {
    const letter = key.length === 1 && /[a-z]/i.test(key);
    const single = Array.from(key).length === 1;
    const code = letter
      ? `Key${key.toUpperCase()}`
      : /^[0-9]$/.test(key)
        ? `Digit${key}`
        : key === " "
          ? "Space"
          : single
            ? ""
            : key;
    const keyCode = KEY_CODES[key] || (single ? key.toUpperCase().charCodeAt(0) : 0);
    const shown = letter && held.shiftKey ? key.toUpperCase() : key;
    return { key: shown, code, keyCode, which: keyCode, ...held };
  };
  /** Sends Enter to `el`; false when the page took it for itself. */
  const sendEnter = (el: any): boolean => {
    const init = keyInit("Enter", heldKeys(null));
    const go = fire(el, "keydown", win.KeyboardEvent, init);
    const typed = go && fire(el, "keypress", win.KeyboardEvent, init);
    fire(el, "keyup", win.KeyboardEvent, init);
    return typed;
  };
  const submitFrom = (el: any) => {
    const form = el.form;
    if (!form) return;
    // The browser's own rule: Enter presses the form's submit button.
    const button = (Array.from(form.elements || []) as any[]).find(
      (item) =>
        (tagOf(item) === "button" && (item.type || "submit") === "submit") ||
        (tagOf(item) === "input" && (item.type === "submit" || item.type === "image")),
    );
    if (button) {
      if (!isDisabled(button)) button.click();
    } else if (form.requestSubmit) form.requestSubmit();
    else form.submit();
  };
  const typeInto = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    const text = String((args && args.text) || "");
    const tag = tagOf(el);
    const field = tag === "input" || tag === "textarea";
    const type = (el.getAttribute("type") || "text").toLowerCase();
    if (isDisabled(el)) return { error: "disabled" };
    if (isFileInput(el)) return { error: "file_input" };
    if (tag === "input" && UNTYPED.includes(type)) return { error: "not_editable" };
    if (field && el.readOnly) return { error: "read_only" };
    if (!field && tag !== "select" && !editable(el)) return { error: "not_editable" };
    const option = tag === "select" ? optionFor(el, text) : 0;
    if (option < 0) return { error: "no_option", options: optionNames(el) };
    if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
    if (el.focus) el.focus();
    const typed = { data: text, inputType: "insertText" };
    if (tag === "select") {
      el.selectedIndex = option;
      fire(el, "input", win.Event);
      fire(el, "change", win.Event);
    } else if (field) {
      const before = el.value;
      setValue(el, text);
      if (!took(el, text)) {
        setValue(el, before);
        return { error: "bad_value" };
      }
      fire(el, "input", win.InputEvent || win.Event, typed);
      fire(el, "change", win.Event);
    } else if (!insertText(el, text)) {
      el.textContent = text;
      fire(el, "input", win.InputEvent || win.Event, typed);
    }
    if (args && args.submit && sendEnter(el)) submitFrom(el);
    return { ok: true };
  };

  const TEXTLESS = ["checkbox", "radio", "button", "submit", "reset", "file", "image", "range"];
  const isTextField = (el: any): boolean =>
    tagOf(el) === "textarea" ||
    (tagOf(el) === "input" && TEXTLESS.indexOf((el.type || "text").toLowerCase()) < 0);
  /** Puts `text` where the caret is, or deletes `by` characters (-1 before it, 1 after). */
  const edit = (el: any, text: string, by: number) => {
    if (el.readOnly || isDisabled(el)) return;
    const kind = by < 0 ? "deleteContentBackward" : by > 0 ? "deleteContentForward" : "insertText";
    if (!isTextField(el)) {
      if (!editable(el)) return;
      editCommand(by < 0 ? "delete" : by > 0 ? "forwardDelete" : "insertText", text);
      return;
    }
    const value = String(el.value);
    let start = value.length;
    let end = value.length;
    try {
      // A number or email field has no caret to ask for.
      if (typeof el.selectionStart === "number") {
        start = el.selectionStart;
        end = el.selectionEnd;
      }
    } catch {
      // The end, then.
    }
    if (by && start === end) {
      if (by < 0) start = Math.max(0, start - 1);
      else end = Math.min(value.length, end + 1);
    }
    if (start === end && !text) return;
    const init = { data: text || null, inputType: kind };
    if (!fire(el, "beforeinput", win.InputEvent || win.Event, init)) return;
    setValue(el, value.slice(0, start) + text + value.slice(end));
    try {
      el.setSelectionRange(start + text.length, start + text.length);
    } catch {
      // No caret to put back.
    }
    fire(el, "input", win.InputEvent || win.Event, init);
  };
  const focusable = (): any[] => {
    const all = Array.from(
      (frame ? root : doc).querySelectorAll(
        "a[href], button, input, select, textarea, summary, iframe, [tabindex], [contenteditable='true']",
      ),
    ) as any[];
    const usable = all.filter(
      (el) =>
        !isDisabled(el) &&
        !ours(el) &&
        Number(el.getAttribute("tabindex") || 0) >= 0 &&
        el.getAttribute("type") !== "hidden" &&
        lineOf(el).every((node) => !hidden(node)),
    );
    const order = (el: any) => Number(el.getAttribute("tabindex")) || 0;
    // Positive tabindexes first, in their order; the rest as in the page.
    return [
      ...usable.filter((el) => order(el) > 0).sort((a, b) => order(a) - order(b)),
      ...usable.filter((el) => order(el) <= 0),
    ];
  };
  const isInput = (el: any, types: string[]): boolean =>
    tagOf(el) === "input" && types.indexOf((el.getAttribute("type") || "").toLowerCase()) >= 0;
  /** What Enter presses. */
  const isButton = (el: any): boolean =>
    tagOf(el) === "button" ||
    tagOf(el) === "summary" ||
    isInput(el, ["button", "submit", "reset", "image"]);
  /** What Space presses: Enter in a checkbox or radio button sends its form instead. */
  const isPressable = (el: any): boolean => isButton(el) || isInput(el, ["checkbox", "radio"]);
  const step = (el: any, up: boolean): boolean => {
    if (tagOf(el) === "select") {
      const options = el.options;
      let at = el.selectedIndex + (up ? -1 : 1);
      while (options[at] && options[at].disabled) at += up ? -1 : 1;
      if (!options[at]) return true;
      el.selectedIndex = at;
    } else if (tagOf(el) === "input" && (el.type === "number" || el.type === "range")) {
      try {
        if (up) el.stepUp();
        else el.stepDown();
      } catch {
        return true;
      }
    } else return false;
    fire(el, "input", win.Event);
    fire(el, "change", win.Event);
    return true;
  };
  const caret = (el: any, key: string, extend: boolean): boolean => {
    if (!isTextField(el)) return false;
    try {
      const size = String(el.value).length;
      const start = el.selectionStart;
      const end = el.selectionEnd;
      if (typeof start !== "number") return true;
      const back = key === "ArrowLeft";
      const to =
        key === "Home"
          ? 0
          : key === "End"
            ? size
            : start !== end && !extend
              ? back
                ? start
                : end
              : back
                ? Math.max(0, start - 1)
                : Math.min(size, end + 1);
      if (!extend) el.setSelectionRange(to, to);
      else if (back || key === "Home") el.setSelectionRange(to, end, "backward");
      else el.setSelectionRange(start, to, "forward");
    } catch {
      // A field without a caret.
    }
    return true;
  };
  /** The element with the keyboard, inside shadow roots too. */
  const focused = (): any => {
    let el = (frame ? root : doc).activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return el || (frame ? frame : doc.body || doc.documentElement);
  };
  /**
   * Presses a key on an element, or on whatever has the keyboard, and does
   * what a browser would next when the page leaves the key alone.
   */
  const press = (args: any) => {
    const ref = args && args.ref;
    const el = ref ? element(ref) : focused();
    if (!el) return { error: ref ? "stale" : "no_page" };
    if (isDisabled(el)) return { error: "disabled" };
    if (ref) {
      if (el.scrollIntoView) el.scrollIntoView({ block: "center", inline: "center" });
      if (el.focus) el.focus();
    }
    const asked = String((args && args.key) || "");
    // The name a page's `code` has for it, which an agent may use as well.
    const key = asked === "Space" ? " " : asked;
    const held = heldKeys(args && args.modifiers);
    const command = held.ctrlKey || held.metaKey;
    const single = Array.from(key).length === 1;
    const init = keyInit(key, held);
    const shown = init.key;
    const picker = watchPicker();
    try {
      const go = fire(el, "keydown", win.KeyboardEvent, init);
      const types = !command && !held.altKey && (single || key === "Enter");
      const typed = !go || !types || fire(el, "keypress", win.KeyboardEvent, init);
      if (go && typed) {
        const text = isTextField(el) || editable(el);
        if (command && key.toLowerCase() === "a") {
          if (isTextField(el) && el.select) el.select();
          else if (win.getSelection) {
            win.getSelection().selectAllChildren(editable(el) ? el : frame ? root : doc.body);
          }
        } else if (command) {
          // A shortcut: the page's handlers had it, and nothing else happens.
        } else if (key === "Enter") {
          if (tagOf(el) === "textarea" || editable(el)) edit(el, "\n", 0);
          else if (isButton(el) || (tagOf(el) === "a" && el.hasAttribute("href"))) el.click();
          else if (tagOf(el) === "input") submitFrom(el);
        } else if (key === "Tab") {
          const list = focusable();
          const at = list.indexOf(el);
          const next = held.shiftKey
            ? list[at < 0 ? list.length - 1 : at - 1] || list[list.length - 1]
            : list[at + 1] || list[0];
          if (next && next.focus) next.focus();
        } else if (key === "Escape") {
          const open = (frame ? root : doc).querySelectorAll("dialog[open]");
          const top = open[open.length - 1];
          if (top && fire(top, "cancel", win.Event, { bubbles: false }) && top.close) top.close();
        } else if (key === "Backspace") edit(el, "", -1);
        else if (key === "Delete") edit(el, "", 1);
        else if (key === "ArrowUp" || key === "ArrowDown") {
          if (!step(el, key === "ArrowUp") && !text) {
            scrollNode(pageScroller(false), 0, key === "ArrowUp" ? -40 : 40);
          }
        } else if (["ArrowLeft", "ArrowRight", "Home", "End"].indexOf(key) >= 0) {
          if (!caret(el, key, held.shiftKey) && !text) {
            const by = key === "Home" ? -1e7 : key === "End" ? 1e7 : 0;
            const across = key === "ArrowLeft" ? -40 : key === "ArrowRight" ? 40 : 0;
            scrollNode(pageScroller(across !== 0), across, by);
          }
        } else if (key === "PageUp" || key === "PageDown") {
          const page = viewport().height * 0.9;
          scrollNode(pageScroller(false), 0, key === "PageUp" ? -page : page);
        } else if (key === " " && isPressable(el)) {
          // Pressed when the key comes up, below.
        } else if (single && !held.altKey && text) edit(el, shown, 0);
      }
      const up = fire(el, "keyup", win.KeyboardEvent, init);
      if (go && typed && up && key === " " && !command && isPressable(el)) el.click();
    } finally {
      picker.off();
    }
    return picker.input ? { ok: true, picker: true } : { ok: true };
  };

  const select = (args: any) => {
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    if (tagOf(el) !== "select") return { error: "not_select" };
    const values: any[] = Array.isArray(args.values) ? args.values : [];
    if (!el.multiple && values.length > 1) return { error: "one_option" };
    const options = Array.from(el.options) as any[];
    const label = (option: any) => squash(option.label || option.textContent, 500);
    const chosen: any[] = [];
    for (const value of values) {
      const wanted = String(value);
      const found =
        options.find((option) => option.value === wanted) ||
        options.find((option) => label(option) === squash(wanted, 500));
      if (!found) {
        return { error: "no_option", missing: wanted, options: options.slice(0, 50).map(label) };
      }
      const group = found.parentElement;
      if (isDisabled(el) || isDisabled(found) || (tagOf(group) === "optgroup" && group.disabled)) {
        return { error: "disabled" };
      }
      chosen.push(found);
    }
    if (el.focus) el.focus();
    for (const option of options) {
      const on = chosen.indexOf(option) >= 0;
      if (el.multiple) option.selected = on;
      else if (on) el.selectedIndex = options.indexOf(option);
    }
    fire(el, "input", win.Event);
    fire(el, "change", win.Event);
    return { ok: true, selected: chosen.map(label) };
  };

  const pageRoot = (): any => frame || doc.scrollingElement || doc.documentElement;
  /** Whether `el` scrolls on the axis, by its own style or as the page. */
  const scrolls = (el: any, across: boolean): boolean => {
    const room = across ? el.scrollWidth - el.clientWidth : el.scrollHeight - el.clientHeight;
    if (room < 1) return false;
    if (el === pageRoot()) return true;
    const style = win.getComputedStyle(el);
    return /auto|scroll|overlay/.test(across ? style.overflowX : style.overflowY);
  };
  /** What scrolls around `start` on the axis, up through shadow roots, if anything does. */
  const scrollerOf = (start: any, across: boolean): any => {
    for (let node = start; node; node = node.parentNode || node.host) {
      if (node.nodeType === 1 && scrolls(node, across)) return node;
      if (frame && node === frame) break;
    }
    return null;
  };
  /** What is in the middle of what the page shows now. */
  const inMiddle = (): any => {
    if (!doc.elementsFromPoint) return null;
    const size = viewport();
    const at = frame ? frame.getBoundingClientRect() : { left: 0, top: 0 };
    const under = doc.elementsFromPoint(at.left + size.width / 2, at.top + size.height / 2);
    for (const node of under) if (!ours(node)) return node;
    return null;
  };
  /** What scrolls when the page does: the document, or an app's one big pane. */
  const pageScroller = (across: boolean): any => {
    const page = pageRoot();
    if (frame || scrolls(page, across)) return page;
    let best = page;
    let size = 0;
    const all = doc.querySelectorAll("body *");
    for (let i = 0; i < all.length && i < 5000; i += 1) {
      const area = all[i].clientWidth * all[i].clientHeight;
      if (area > size && !ours(all[i]) && scrolls(all[i], across)) {
        best = all[i];
        size = area;
      }
    }
    return best;
  };
  const scrollNode = (node: any, dx: number, dy: number) => {
    const left = node.scrollLeft + dx;
    const top = node.scrollTop + dy;
    // At once, whatever the page's own scroll behaviour is.
    if (node.scrollTo) node.scrollTo({ left, top, behavior: "instant" });
    else {
      node.scrollLeft = left;
      node.scrollTop = top;
    }
  };
  /**
   * Scrolls by a distance, by most of a screenful in a direction, or to an
   * end; an element alone is brought into view. With an element, what scrolls
   * around it moves; a direction alone moves what is in the middle of the
   * page. Answers where that ended, in CSS pixels.
   */
  const scroll = (args: any) => {
    const ref = args && args.ref;
    const el = ref ? element(ref) : null;
    if (ref && !el) return { error: "stale" };
    const dx = Number(args && args.dx) || 0;
    const dy = Number(args && args.dy) || 0;
    const to = args && args.to;
    const direction = String((args && args.direction) || "");
    const across = direction === "left" || direction === "right" || (!!dx && !dy && !to);
    const node = scrollerOf(el || (direction ? inMiddle() : null), across) || pageScroller(across);
    if (direction) {
      const page = (across ? node.clientWidth : node.clientHeight) * 0.85;
      const steps: Record<string, [number, number]> = {
        up: [0, -page],
        down: [0, page],
        left: [-page, 0],
        right: [page, 0],
        top: [0, -node.scrollTop],
        bottom: [0, node.scrollHeight],
      };
      const step = steps[direction];
      if (!step) return { error: "bad_direction" };
      scrollNode(node, step[0], step[1]);
    } else if (to === "top") scrollNode(node, 0, -node.scrollTop);
    else if (to === "bottom") scrollNode(node, 0, node.scrollHeight);
    else if (dx || dy) scrollNode(node, dx, dy);
    else if (el && el.scrollIntoView) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    }
    return {
      ok: true,
      x: Math.round(node.scrollLeft),
      y: Math.round(node.scrollTop),
      maxX: Math.max(0, node.scrollWidth - node.clientWidth),
      maxY: Math.max(0, node.scrollHeight - node.clientHeight),
    };
  };

  /**
   * One step of a drag: `start`, `over`, then `drop` (or `cancel`). They come
   * as calls of their own, so the page draws and reacts in between.
   */
  let drag: any = null;
  const endDrag = () => {
    if (drag) for (const cover of drag.covers) cover.style.pointerEvents = "";
    drag = null;
  };
  const dragStep = (args: any) => {
    const step = args && args.step;
    if (step === "start") {
      endDrag();
      const from = element(args.from);
      const to = element(args.to);
      if (!from || !to) return { error: "stale" };
      if (from.scrollIntoView) from.scrollIntoView({ block: "center", inline: "center" });
      // A page that looks under the pointer must not find rein's own cover.
      const covers = Array.from(doc.querySelectorAll(`[${MARK}]`)) as any[];
      for (const cover of covers) cover.style.pointerEvents = "none";
      const at = { ...centerOf(from), button: 0, buttons: 1 };
      drag = { from, to, covers, native: null, data: null, at };
      pointAt(from, "down", at);
      if (!mouseAt(from, "down", at)) return { ok: true };
      const native = lineOf(from).find((node) => node.draggable === true);
      if (native && typeof win.DataTransfer === "function") {
        const data = new win.DataTransfer();
        const Drag = win.DragEvent || win.MouseEvent;
        if (fire(native, "dragstart", Drag, { ...at, dataTransfer: data })) {
          drag.native = native;
          drag.data = data;
          // The browser takes the pointer away for its own drag.
          pointAt(from, "cancel", at);
        }
      }
      return { ok: true };
    }
    if (!drag) return { error: "no_drag" };
    const { from, to, native, data } = drag;
    const Drag = win.DragEvent || win.MouseEvent;
    if (step === "cancel" || !to.isConnected) {
      if (native) fire(native, "dragend", Drag, { ...drag.at, dataTransfer: data });
      else {
        pointAt(doc, "cancel", drag.at);
        mouseAt(doc, "up", { ...drag.at, buttons: 0 });
      }
      endDrag();
      return step === "cancel" ? { ok: true } : { error: "stale" };
    }
    if (step === "over") {
      if (to.scrollIntoView) to.scrollIntoView({ block: "nearest", inline: "nearest" });
      const start = drag.at;
      const end = centerOf(to);
      for (let i = 1; i <= 5; i += 1) {
        const at = {
          ...start,
          clientX: start.clientX + ((end.clientX - start.clientX) * i) / 5,
          clientY: start.clientY + ((end.clientY - start.clientY) * i) / 5,
        };
        // Early moves are still over what is dragged, the last over its goal.
        const over = i < 4 && from.isConnected ? from : to;
        if (native) {
          fire(native, "drag", Drag, { ...at, dataTransfer: data });
        } else {
          pointAt(over, "move", at);
          mouseAt(over, "move", at);
        }
        drag.at = at;
      }
      if (native) {
        fire(to, "dragenter", Drag, { ...drag.at, dataTransfer: data });
        // A target takes a drop by cancelling this event.
        drag.taken = !fire(to, "dragover", Drag, { ...drag.at, dataTransfer: data });
      }
      return { ok: true };
    }
    const at = drag.at;
    const taken = native ? !fire(to, "dragover", Drag, { ...at, dataTransfer: data }) : true;
    if (native) {
      fire(to, taken ? "drop" : "dragleave", Drag, { ...at, dataTransfer: data });
      if (native.isConnected) fire(native, "dragend", Drag, { ...at, dataTransfer: data });
    } else {
      pointAt(to, "up", { ...at, buttons: 0 });
      mouseAt(to, "up", { ...at, buttons: 0 });
    }
    endDrag();
    return { ok: true, taken };
  };

  /** The parts of files on their way to an input, by the upload's own name. */
  let staged: any = null;
  const filePart = (args: any) => {
    if (!staged || staged.id !== args.id) staged = { id: args.id, files: [] };
    const text = win.atob(String(args.data || ""));
    const bytes = new win.Uint8Array(text.length);
    for (let i = 0; i < text.length; i += 1) bytes[i] = text.charCodeAt(i);
    const at = Number(args.file) || 0;
    if (!staged.files[at]) staged.files[at] = [];
    staged.files[at].push(bytes);
    return { ok: true };
  };
  const upload = (args: any) => {
    const parts = staged && args && staged.id === args.id ? staged.files : [];
    staged = null;
    const el = element(args && args.ref);
    if (!el) return { error: "stale" };
    const names: any[] = Array.isArray(args.files) ? args.files : [];
    let input: any = isFileInput(el) ? el : isFileInput(el.control) ? el.control : null;
    if (!input && el.querySelector) input = el.querySelector('input[type="file"]');
    if (!input) {
      // A button of the page's own: press it and see which input it opens.
      const picker = watchPicker();
      try {
        el.click();
      } finally {
        picker.off();
      }
      input = picker.input;
    }
    if (!input) return { error: "no_file_input" };
    if (isDisabled(input)) return { error: "disabled" };
    if (names.length > 1 && !input.multiple) return { error: "one_file" };
    // A page that loaded again meanwhile lost what was on its way.
    const whole = names.every((file: any, i: number) => {
      let size = 0;
      for (const part of parts[i] || []) size += part.length;
      return size === file.size;
    });
    if (!whole) return { error: "incomplete" };
    const data = new win.DataTransfer();
    names.forEach((file: any, i: number) => {
      data.items.add(new win.File(parts[i] || [], String(file.name), { type: String(file.mime) }));
    });
    input.files = data.files;
    if (!input.files || input.files.length !== names.length) return { error: "not_taken" };
    fire(input, "input", win.Event);
    fire(input, "change", win.Event);
    return { ok: true };
  };

  /** Whether an element shows: drawn, and nothing around it hidden. */
  const shows = (el: any): boolean =>
    lineOf(el).every((node) => !hidden(node)) &&
    (!el.checkVisibility || el.checkVisibility() !== false);
  /** Whether what a wait is for is there now. */
  const check = (args: any) => {
    const words = args && args.text ? squash(args.text, 1000) : "";
    const reads = (text: any) => !words || squash(text, 5000000).indexOf(words) >= 0;
    const url = pageUrl();
    if (!args || !args.selector) return { met: !words || pageReads(reads), url };
    let found: any;
    try {
      found = root.querySelectorAll(String(args.selector));
    } catch {
      return { error: "bad_selector" };
    }
    for (let i = 0; i < found.length; i += 1) {
      if (!ours(found[i]) && shows(found[i]) && reads(textOf(found[i]))) {
        return { met: true, url };
      }
    }
    return { met: false, url };
  };

  const inspect = () => ({ ...viewport() });

  /**
   * Runs an agent's script with the page's cookies and storage out of its
   * reach, and answers with what it returned, as text. The rule holds while
   * the script runs, which is why it may not answer with a promise. It keeps
   * a script from reading them; the wall that matters is around the tab,
   * which has none of the person's sessions in the first place.
   */
  const evaluate = (run: any) => {
    if (typeof run !== "function") return { error: "no_script" };
    const undo: any[] = [];
    const deny = () => {
      throw new win.Error("rein keeps cookies and storage from scripts");
    };
    const close = (start: any, name: string): boolean => {
      let owner = start;
      while (owner && !Object.hasOwn(owner, name)) {
        owner = Object.getPrototypeOf(owner);
      }
      if (!owner) return true;
      const before = Object.getOwnPropertyDescriptor(owner, name) as PropertyDescriptor;
      if (!before.configurable) return false;
      try {
        Object.defineProperty(owner, name, {
          configurable: true,
          enumerable: !!before.enumerable,
          get: deny,
          set: deny,
        });
      } catch {
        return false;
      }
      undo.push(() => Object.defineProperty(owner, name, before));
      return true;
    };
    const proto = (name: string) => win[name] && win[name].prototype;
    const doors: [any, string[]][] = [
      [doc, ["cookie"]],
      [win, ["localStorage", "sessionStorage", "indexedDB", "caches", "cookieStore", "open"]],
      [win.navigator, ["credentials", "serviceWorker"]],
      [proto("Storage"), ["getItem", "setItem", "removeItem", "clear", "key"]],
      [proto("IDBFactory"), ["open", "databases", "deleteDatabase"]],
      [proto("CookieStore"), ["get", "getAll", "set", "delete"]],
      [proto("CacheStorage"), ["open", "match", "keys", "has", "delete"]],
      // A frame of the page's own site has doors of its own.
      [proto("HTMLIFrameElement"), ["contentWindow", "contentDocument"]],
    ];
    try {
      for (const [owner, names] of doors) {
        for (const name of names) if (owner && !close(owner, name)) return { error: "not_guarded" };
      }
      const value = run.call(undefined);
      if (value && typeof value.then === "function") return { error: "promise" };
      let text: any;
      if (value && value.nodeType === 1) text = `<${tagOf(value)}> ${selectorOf(value)}`;
      else if (typeof value === "string") text = value;
      else if (typeof value === "function" || typeof value === "symbol") text = String(value);
      else {
        try {
          text = JSON.stringify(value, null, 2);
        } catch {
          text = String(value);
        }
      }
      text = String(text);
      const max = 32000;
      return { ok: true, text: text.slice(0, max), truncated: text.length > max };
    } catch (caught: any) {
      return { error: "threw", message: squash((caught && caught.message) || caught, 500) };
    } finally {
      for (const back of undo.reverse()) back();
    }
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
      if (!event.isTrusted || inserting) return;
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
    v: 2,
    pickStart,
    pickPoll,
    pickCancel,
    snapshot,
    click,
    type: typeInto,
    press,
    hover,
    drag: dragStep,
    select,
    scroll,
    filePart,
    upload,
    check,
    hasText,
    inspect,
    evaluate,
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
  | "press"
  | "hover"
  | "drag"
  | "select"
  | "scroll"
  | "filePart"
  | "upload"
  | "check"
  | "hasText"
  | "inspect"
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
 * The text that runs an agent's script (a function body) in a real page,
 * under the runtime's guard. The script is part of the text, not a string the
 * page evaluates, so a page's own script policy does not refuse it. One that
 * does not parse runs nothing at all, and the shell answers with nothing.
 */
export function evaluateCall(script: string): string {
  return `(function(){try{var api=(${pageRuntime.toString()})(window,document,document,null);return api.evaluate(function(){\n${script}\n});}catch(e){return {error:String(e&&e.message||e)};}})()`;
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
    // The agent's own edit of a rich text field reads as trusted (`editCommand`).
    if (!state.on || set.inserting || !fromPerson(event)) return;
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
  const set: any = (on: any, label: any) => {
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

/**
 * Notes what goes wrong in an agent's tab from the start of its page
 * (ADR-259): errors nobody caught, promises nobody handled, scripts and
 * styles that did not load, and `console.error` and `console.warn`. The
 * agent reads them with the page (`pageRuntime`'s `snapshot`): a blank page
 * otherwise says nothing about why.
 *
 * It keeps the last 50, each cut short, and of an object the page logs only
 * its kind, or an error's name and message. Everything noted is the page's
 * own word. Like `pageRuntime` it must stay self-contained.
 */
export function errorWatch(win: any): void {
  if (win !== win.top || win.__reinErrors) return;
  const log: any[] = [];
  try {
    Object.defineProperty(win, "__reinErrors", { value: log });
  } catch {
    return;
  }
  const wordsOf = (value: any): string => {
    try {
      if (value instanceof win.Error) return `${value.name}: ${value.message}`;
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        return String(value);
      }
      return Object.prototype.toString.call(value);
    } catch {
      return "(unreadable)";
    }
  };
  const keep = (kind: string, text: string) => {
    const words = text.slice(0, 500);
    const last = log[log.length - 1];
    if (last && last.kind === kind && last.text === words) {
      last.times += 1;
      return;
    }
    log.push({ kind, text: words, times: 1 });
    if (log.length > 50) log.shift();
  };
  win.addEventListener(
    "error",
    (event: any) => {
      const from = event.target;
      if (from && from !== win && from.tagName) {
        const tag = String(from.tagName).toLowerCase();
        // A broken picture is not why a page does not work.
        if (tag !== "script" && tag !== "link") return;
        keep("not loaded", `${tag} ${String(from.src || from.href || "")}`);
        return;
      }
      const at = event.filename ? ` (${event.filename}:${event.lineno})` : "";
      const words = String(event.message || wordsOf(event.error)).replace(/^Uncaught /, "");
      keep("uncaught", words + at);
    },
    true,
  );
  win.addEventListener("unhandledrejection", (event: any) => {
    keep("unhandled rejection", wordsOf(event.reason));
  });
  const con = win.console;
  for (const kind of ["error", "warn"]) {
    const write = con && con[kind];
    if (typeof write !== "function") continue;
    con[kind] = function (this: any) {
      const words: string[] = [];
      // biome-ignore lint/complexity/noArguments: a rest parameter needs a helper in an older build target.
      for (let i = 0; i < arguments.length && i < 8; i += 1) words.push(wordsOf(arguments[i]));
      keep(`console.${kind}`, words.join(" "));
      // biome-ignore lint/complexity/noArguments: as above.
      return write.apply(this, arguments);
    };
  }
}

/** The document-start script of an agent's tab: the note of its page's errors. */
export const ERROR_WATCH_SCRIPT = `(function(){try{(${errorWatch.toString()})(window);}catch(e){}})();`;

/** The runtime bound to a demo page's shadow root (demo mode only). */
export function demoPageApi(root: ShadowRoot, host: HTMLElement): PageApi {
  return pageRuntime(window, document, root, host) as PageApi;
}
