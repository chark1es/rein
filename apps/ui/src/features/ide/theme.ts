import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { EditorView } from "@codemirror/view";
import { tags } from "@lezer/highlight";

/**
 * CodeMirror's skin in rein tokens (DESIGN.md).
 *
 * Every colour is a CSS custom property, so light and dark are the same
 * stylesheet: the token layer swaps values when `.dark` is on the root. Nothing
 * here reintroduces a code-editor palette of its own.
 */
export const reinEditorTheme = EditorView.theme(
  {
    "&": {
      height: "100%",
      color: "var(--fg)",
      backgroundColor: "var(--bg-sunk)",
      fontFamily: "var(--mono)",
      fontSize: "12.5px",
    },
    ".cm-scroller": {
      fontFamily: "inherit",
      lineHeight: "20px",
      overflow: "auto",
    },
    ".cm-content": {
      padding: "8px 0",
      caretColor: "var(--accent)",
    },
    ".cm-line": {
      padding: "0 16px 0 6px",
    },
    ".cm-cursor, .cm-dropCursor": {
      borderLeftColor: "var(--accent)",
      borderLeftWidth: "2px",
    },
    "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
      backgroundColor: "var(--sel)",
    },
    ".cm-activeLine": {
      backgroundColor: "color-mix(in oklch, var(--hover) 55%, transparent)",
    },
    ".cm-gutters": {
      backgroundColor: "transparent",
      color: "var(--fg-3)",
      border: "none",
      fontFamily: "var(--mono)",
      fontSize: "12.5px",
    },
    ".cm-activeLineGutter": {
      backgroundColor: "transparent",
      color: "var(--fg)",
    },
    ".cm-lineNumbers .cm-gutterElement": {
      minWidth: "52px",
      padding: "0 16px 0 6px",
    },
    ".cm-foldGutter": { color: "var(--fg-3)" },
    ".cm-selectionMatch": { backgroundColor: "var(--sel)" },
    ".cm-searchMatch": {
      backgroundColor: "var(--sel)",
      outline: "1px solid var(--accent)",
    },
    ".cm-searchMatch.cm-searchMatch-selected": {
      backgroundColor: "var(--accent)",
      color: "var(--accent-fg)",
    },
    // The token spans inside the match carry their own colours.
    ".cm-searchMatch-selected *": { color: "inherit" },
    ".cm-matchingBracket": {
      backgroundColor: "var(--sel)",
      outline: "1px solid var(--accent)",
    },
    ".cm-tooltip": {
      backgroundColor: "var(--bg-raised)",
      border: "1px solid var(--line)",
      borderRadius: "8px",
      color: "var(--fg)",
    },
    ".cm-panels": {
      backgroundColor: "var(--bg)",
      color: "var(--fg-2)",
      fontFamily: "var(--font)",
    },
    ".cm-panels-top": { borderBottom: "1px solid var(--line)" },
    ".cm-panel.cm-search": {
      padding: "6px 36px 6px 12px",
      fontSize: "12px",
      "& input, & button, & label": { margin: "2px 6px 2px 0" },
      "& label": { display: "inline-flex", alignItems: "center", gap: "4px", fontSize: "12px" },
      "& input[type=checkbox]": { margin: "0", accentColor: "var(--accent)" },
      "& [name=close]": {
        top: "6px",
        right: "8px",
        width: "24px",
        height: "24px",
        borderRadius: "6px",
        color: "var(--fg-3)",
        fontSize: "14px",
        cursor: "default",
      },
      "& [name=close]:hover": { backgroundColor: "var(--hover)", color: "var(--fg)" },
      "& :focus-visible": { outline: "2px solid var(--focus)", outlineOffset: "-1px" },
    },
    ".cm-textfield": {
      height: "24px",
      padding: "0 6px",
      border: "1px solid var(--line)",
      borderRadius: "6px",
      backgroundColor: "var(--bg-sunk)",
      color: "var(--fg)",
      fontFamily: "var(--mono)",
      fontSize: "12px",
    },
    ".cm-button": {
      height: "24px",
      padding: "0 8px",
      border: "none",
      borderRadius: "6px",
      backgroundColor: "var(--bg-raised)",
      backgroundImage: "none",
      boxShadow: "inset 0 0 0 1px var(--line-2)",
      color: "var(--fg)",
      fontSize: "12px",
    },
    ".cm-button:hover": { backgroundColor: "var(--hover)" },
    ".cm-placeholder": { color: "var(--fg-3)" },
  },
  { dark: false },
);

const highlight = HighlightStyle.define([
  { tag: [tags.keyword, tags.modifier, tags.operatorKeyword], color: "var(--syn-kw)" },
  { tag: [tags.string, tags.special(tags.string)], color: "var(--syn-str)" },
  { tag: [tags.number, tags.bool, tags.null], color: "var(--fg-2)" },
  {
    tag: [tags.comment, tags.lineComment, tags.blockComment],
    color: "var(--syn-cm)",
  },
  { tag: [tags.typeName, tags.className, tags.namespace], color: "var(--syn-fn)" },
  {
    tag: [tags.function(tags.variableName), tags.function(tags.propertyName)],
    color: "var(--syn-fn)",
  },
  { tag: [tags.propertyName, tags.attributeName], color: "var(--fg)" },
  { tag: [tags.variableName], color: "var(--fg)" },
  { tag: [tags.tagName], color: "var(--syn-kw)" },
  { tag: [tags.attributeValue], color: "var(--syn-str)" },
  { tag: [tags.heading], color: "var(--syn-fn)", fontWeight: "600" },
  { tag: [tags.strong], fontWeight: "600" },
  { tag: [tags.emphasis], fontStyle: "italic" },
  { tag: [tags.link, tags.url], color: "var(--syn-str)", textDecoration: "underline" },
  { tag: [tags.invalid], color: "var(--danger)" },
]);

export const reinHighlighting = syntaxHighlighting(highlight);
