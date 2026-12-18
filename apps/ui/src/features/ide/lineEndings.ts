/**
 * Line endings between a file on disk and the editor.
 *
 * CodeMirror splits on `\r\n`, `\r` and `\n` and joins with `\n`, so the
 * editor only ever holds LF text. The tab keeps the file's own bytes: what the
 * editor reports is mapped back onto the file's line ending here, so opening a
 * CRLF file is not an edit and saving one keeps its endings.
 */

/** The text as the editor holds it: every line break is `\n`. */
export function normalizeLineEndings(text: string): string {
  return text.includes("\r") ? text.replace(/\r\n?/g, "\n") : text;
}

/** The line break used most often in `text`; a tie or no break at all is `\n`. */
export function dominantLineEnding(text: string): "\n" | "\r\n" | "\r" {
  let crlf = 0;
  let cr = 0;
  let lf = 0;
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code === 13) {
      if (text.charCodeAt(index + 1) === 10) {
        crlf += 1;
        index += 1;
      } else {
        cr += 1;
      }
    } else if (code === 10) {
      lf += 1;
    }
  }
  if (crlf > lf && crlf >= cr) return "\r\n";
  if (cr > lf && cr > crlf) return "\r";
  return "\n";
}

// The baseline is the same string for every keystroke in a tab, so its
// normalised form is worth keeping rather than rebuilding per keystroke.
let baselineCache: { source: string; normalized: string; ending: "\n" | "\r\n" | "\r" } | null =
  null;

function baseline(source: string) {
  if (baselineCache?.source !== source) {
    baselineCache = {
      source,
      normalized: normalizeLineEndings(source),
      ending: dominantLineEnding(source),
    };
  }
  return baselineCache;
}

/**
 * Maps the editor's LF text back onto the file's line endings.
 *
 * `original` is the text last read from or written to disk. When the editor
 * holds exactly that text, the file's own bytes come back, so a mixed-ending
 * file that is opened, or edited and undone, is never dirty. Otherwise every
 * line break takes the file's most common ending.
 */
export function restoreLineEndings(editorText: string, original: string): string {
  if (!original.includes("\r")) return editorText;
  const base = baseline(original);
  if (editorText === base.normalized) return original;
  const text = normalizeLineEndings(editorText);
  return base.ending === "\n" ? text : text.replace(/\n/g, base.ending);
}
