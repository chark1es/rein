import { type Language, LanguageDescription } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { highlightCode, tagHighlighter, tags } from "@lezer/highlight";

import type { DiffTokens, SideTokens } from "./highlight";

/*
 * The grammar side of diff colouring (`highlight.ts`). Loaded with the first
 * diff that needs it, so CodeMirror and Lezer stay out of the startup bundle
 * (ADR-114).
 */

/** Past this size a side is shown plain: the parse would hold up the pane. */
const MAX_HIGHLIGHT_CHARS = 512 * 1024;

/** Lezer tags onto the Quiet syntax classes the editor's palette uses. */
const highlighter = tagHighlighter([
  { tag: [tags.keyword, tags.modifier, tags.operatorKeyword, tags.tagName], class: "q-sk" },
  {
    tag: [tags.string, tags.special(tags.string), tags.attributeValue, tags.regexp, tags.url],
    class: "q-ss",
  },
  { tag: [tags.comment, tags.lineComment, tags.blockComment, tags.docComment], class: "q-sc" },
  {
    tag: [
      tags.function(tags.variableName),
      tags.function(tags.propertyName),
      tags.typeName,
      tags.className,
      tags.namespace,
      tags.heading,
    ],
    class: "q-sf",
  },
]);

/** Splits one side into per-line tokens. A `\r` before a newline is not text. */
export function tokenizeSide(language: Language, source: string): SideTokens {
  const lines: SideTokens = [[]];
  let column = 0;
  const tree = language.parser.parse(source);
  highlightCode(
    source,
    tree,
    highlighter,
    (text, classes) => {
      const line = lines[lines.length - 1];
      if (classes && line)
        line.push({ from: column, to: column + text.length, className: classes });
      column += text.length;
    },
    () => {
      lines.push([]);
      column = 0;
    },
  );
  return lines;
}

function languageFor(path: string | null): LanguageDescription | null {
  if (!path) return null;
  const name = path.split("/").at(-1) ?? path;
  return LanguageDescription.matchFilename(languages, name);
}

/**
 * Both sides' tokens for a file, or `null` when the editor has no grammar for
 * its name. The grammar itself loads on first use.
 */
export async function tokenizeDiff(
  path: string,
  before: string | null,
  after: string | null,
): Promise<DiffTokens | null> {
  const description = languageFor(path);
  if (!description) return null;
  const support = description.support ?? (await description.load());
  const side = (text: string | null) =>
    text !== null && text.length <= MAX_HIGHLIGHT_CHARS
      ? tokenizeSide(support.language, text)
      : null;
  return { before: side(before), after: side(after) };
}
