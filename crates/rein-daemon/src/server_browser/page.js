/**
 * What rein does to a page of the computer's own browser that the browser's
 * input commands cannot (ADR-280). The daemon sends this function's text with
 * `Runtime.callFunctionOn`, in an isolated world: the page's scripts neither
 * see it nor change what it calls. `this` is the element, if there is one.
 */
function reinPage(what, args) {
  const isField = (el) =>
    el instanceof HTMLTextAreaElement ||
    (el instanceof HTMLInputElement &&
      !["checkbox", "radio", "button", "submit", "reset", "file", "image", "range"].includes(
        el.type,
      ));
  const squash = (text) => String(text || "").replace(/\s+/g, " ").trim();
  const shows = (el) => {
    const style = getComputedStyle(el);
    return (
      style.visibility !== "hidden" &&
      (el.checkVisibility ? el.checkVisibility() : style.display !== "none")
    );
  };
  switch (what) {
    // Focuses a field and selects what is in it, for the text that follows.
    case "field": {
      const el = this;
      if (el instanceof HTMLInputElement && el.type === "file") return { error: "file_input" };
      if (el.disabled || el.readOnly) return { error: "disabled" };
      el.scrollIntoView({ block: "center", inline: "center" });
      el.focus();
      if (isField(el)) {
        el.select();
        return { ok: true, empty: !el.value };
      }
      if (el.isContentEditable) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const selection = getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        return { ok: true, empty: !el.textContent };
      }
      return { error: "not_editable" };
    }
    case "select": {
      const el = this;
      if (!(el instanceof HTMLSelectElement)) return { error: "not_select" };
      if (el.disabled) return { error: "disabled" };
      if (args.values.length > 1 && !el.multiple) return { error: "one_option" };
      const options = Array.from(el.options);
      const chosen = [];
      for (const value of args.values) {
        const option =
          options.find((o) => o.value === value && !o.disabled) ||
          options.find((o) => squash(o.label) === squash(value) && !o.disabled);
        if (!option) {
          return {
            error: "no_option",
            missing: value,
            options: options.slice(0, 30).map((o) => squash(o.label)),
          };
        }
        chosen.push(option);
      }
      for (const option of options) option.selected = chosen.includes(option);
      el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return { ok: true, selected: chosen.map((o) => squash(o.label)) };
    }
    case "scroll": {
      const page = document.scrollingElement || document.documentElement;
      let box = page;
      if (this instanceof Element) {
        if (!args.dx && !args.dy && !args.to) {
          this.scrollIntoView({ block: "center", inline: "center" });
          return { ok: true, y: Math.round(page.scrollTop), maxY: page.scrollHeight - page.clientHeight };
        }
        for (let el = this; el && el !== page; el = el.parentElement) {
          const style = getComputedStyle(el);
          const moves = /auto|scroll/;
          if (
            (el.scrollHeight > el.clientHeight && moves.test(style.overflowY)) ||
            (el.scrollWidth > el.clientWidth && moves.test(style.overflowX))
          ) {
            box = el;
            break;
          }
        }
      }
      const maxY = box.scrollHeight - box.clientHeight;
      if (args.to) box.scrollTo({ top: args.to === "top" ? 0 : maxY, behavior: "instant" });
      else box.scrollBy({ left: args.dx, top: args.dy, behavior: "instant" });
      return { ok: true, y: Math.round(box.scrollTop), maxY };
    }
    // Whether what a wait is for is there now.
    case "check": {
      const words = squash(args.text);
      const reads = (el) => !words || squash(el.innerText || el.textContent).includes(words);
      if (!args.selector) return { met: !words || (!!document.body && reads(document.body)) };
      let found;
      try {
        found = document.querySelectorAll(args.selector);
      } catch {
        return { error: "bad_selector" };
      }
      return { met: Array.from(found).some((el) => shows(el) && reads(el)) };
    }
    default:
      return { error: "unknown" };
  }
}
