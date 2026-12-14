/**
 * Copying across typeset math (ADR-149). This module loads with the math
 * chunk: before it arrives there is no formula on the page to copy.
 */
import type { ClipboardEvent } from "react";

/** Elements that start a new line in copied text. */
const LINE_BLOCKS = new Set([
  "ADDRESS",
  "ARTICLE",
  "ASIDE",
  "BLOCKQUOTE",
  "DD",
  "DETAILS",
  "DIV",
  "DL",
  "DT",
  "FIGCAPTION",
  "FIGURE",
  "FOOTER",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "HEADER",
  "HR",
  "LI",
  "OL",
  "P",
  "PRE",
  "SECTION",
  "SUMMARY",
  "TABLE",
  "TR",
  "UL",
]);
/** Of those, the ones a blank line separates, as in the Markdown. */
const PARAGRAPH_BLOCKS = new Set([
  "BLOCKQUOTE",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "OL",
  "P",
  "PRE",
  "TABLE",
  "UL",
]);

/**
 * The plain text of a copied fragment with its block breaks: paragraphs,
 * headings and code blocks apart by a blank line, list items and table rows
 * on their own lines, `<br>` as a newline, table cells by a tab. Written out
 * rather than read from `innerText`, which a detached fragment does not lay
 * out (it would join every block into one line).
 */
export function copiedText(root: Node): string {
  let out = "";
  const breakLine = (blank: boolean) => {
    if (out === "") return;
    const want = blank ? "\n\n" : "\n";
    const trailing = /\n*$/.exec(out)?.[0].length ?? 0;
    if (trailing < want.length) out += want.slice(trailing);
  };
  const walk = (node: Node, inPre: boolean) => {
    // A formula's source, exactly as its author wrote it (spaces included).
    if (node instanceof HTMLElement && node.dataset.copyVerbatim !== undefined) {
      out += node.textContent ?? "";
      return;
    }
    if (node.nodeType === Node.TEXT_NODE) {
      const value = node.nodeValue ?? "";
      if (inPre) {
        out += value;
        return;
      }
      const text = value.replace(/[ \t\r\n]+/g, " ");
      // Whitespace between blocks is layout, not text.
      if (text === " " && (out === "" || out.endsWith("\n"))) return;
      out += out === "" || out.endsWith("\n") ? text.trimStart() : text;
      return;
    }
    if (!(node instanceof Element) && node.nodeType !== Node.DOCUMENT_FRAGMENT_NODE) return;
    const tag = node instanceof Element ? node.tagName : "";
    if (tag === "BR") {
      out += "\n";
      return;
    }
    if ((tag === "TD" || tag === "TH") && node instanceof Element && node.previousElementSibling) {
      out += "\t";
    }
    const block = LINE_BLOCKS.has(tag);
    if (block) breakLine(PARAGRAPH_BLOCKS.has(tag));
    for (const child of node.childNodes) walk(child, inPre || tag === "PRE");
    if (block) breakLine(PARAGRAPH_BLOCKS.has(tag));
  };
  walk(root, false);
  return out
    .split("\n")
    .map((line) => line.replace(/ +$/, ""))
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/**
 * Copying across typeset math gives back what the author wrote: each formula
 * in the selection becomes its TeX source (`$x^2$`, or a ```` ```math ````
 * fence as written), and a selection inside one formula copies that whole
 * formula's source. Block breaks are kept (see {@link copiedText}).
 */
export function copyKeepingTex(event: ClipboardEvent<HTMLElement>): void {
  const selection = window.getSelection();
  if (!selection || selection.rangeCount === 0 || selection.isCollapsed) return;
  const range = selection.getRangeAt(0);
  const start =
    range.commonAncestorContainer instanceof Element
      ? range.commonAncestorContainer
      : range.commonAncestorContainer.parentElement;
  const inside = start?.closest<HTMLElement>("[data-tex-source]");
  if (inside) {
    event.clipboardData.setData("text/plain", inside.dataset.texSource ?? "");
    event.preventDefault();
    return;
  }
  const fragment = range.cloneContents();
  const formulas = fragment.querySelectorAll<HTMLElement>("[data-tex-source]");
  if (formulas.length === 0) return;
  for (const formula of formulas) {
    const source = formula.dataset.texSource ?? "";
    // A display formula is its own block; its source keeps its own lines.
    // An inline one is copied exactly as written, inside the prose around it.
    let replacement: HTMLElement;
    if (formula.classList.contains("rein-math-display")) {
      replacement = Object.assign(document.createElement("pre"), { textContent: source });
    } else {
      replacement = Object.assign(document.createElement("span"), { textContent: source });
      replacement.dataset.copyVerbatim = "";
    }
    formula.replaceWith(replacement);
  }
  event.clipboardData.setData("text/plain", copiedText(fragment));
  event.preventDefault();
}
