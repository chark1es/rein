/**
 * A tiny unified diff for the IDE review pane.
 *
 * The daemon sends both sides as text (`FsDiff`), so the client only needs line
 * alignment. Lines both sides share at the start and end are matched first,
 * then the middle is aligned with Myers' algorithm. In a rewrite, lines found
 * on only one side cost none of the edit budget. Only past that budget does
 * the middle degrade to "all before removed, all after added".
 *
 * Lines are compared without their line ending, the way the daemon counts a
 * turn's changes: a file whose only change is LF to CRLF (a Windows checkout,
 * an editor's setting) is not a wall of removed and added lines. An unchanged
 * line whose ending did change is flagged (`endingChanged`) so the pane can
 * say so. Only a CR right before a newline is an ending; any other CR (a bare
 * one at the end of the file, say) is text. A missing newline at the end of a
 * side is part of the last line, as in git, so adding or removing it is a
 * change and the line says so.
 */
export type DiffLineKind = "context" | "added" | "removed";

export type DiffLine = {
  kind: DiffLineKind;
  /** The line's text without its line ending. */
  text: string;
  /** One-based line number on the old side, when present. */
  oldLine: number | null;
  /** One-based line number on the new side, when present. */
  newLine: number | null;
  /** The line ends its side's text without a newline. */
  noNewline?: boolean;
  /** An unchanged line whose ending changed (LF on one side, CRLF on the other). */
  endingChanged?: boolean;
  /** A line shown as unchanged although its spaces or tabs differ (`ignoreWhitespace`). */
  whitespaceChanged?: boolean;
};

export type DiffOptions = {
  /**
   * Compare lines without their spaces and tabs, so a reindented block is
   * context. Only those two: a no-break space or a byte-order mark is text.
   */
  ignoreWhitespace?: boolean;
};

export type DiffStats = {
  added: number;
  removed: number;
};

/** How a side ends its lines; `null` for an empty side or a single unterminated line. */
export type LineEnding = "lf" | "crlf" | "mixed" | null;

/** The most added plus removed lines the aligner looks for in the middle. */
const MAX_EDITS = 2_000;
/** Line comparisons the aligner may spend, about (old + new lines) × edits. */
const MAX_WORK = 50_000_000;
/** Try a small edit before building sets for a long, mostly unchanged file. */
const QUICK_EDITS = 16;

const KEEP = 0;
const REMOVE = 1;
const ADD = 2;
type Op = typeof KEEP | typeof REMOVE | typeof ADD;

type Side = {
  /** Display text of each line, without `\r\n` or `\n`. */
  text: string[];
  /** What the aligner compares: the text, plus a marker on an unterminated last line. */
  keys: string[];
  /** Each line ended with CRLF. */
  crlf: boolean[];
  /** The last line has no newline after it. */
  open: boolean;
};

/** A key no line can contain, so an unterminated last line never equals a terminated one. */
const OPEN = "\n";

function splitSide(source: string, ignoreWhitespace = false): Side {
  if (source.length === 0) return { text: [], keys: [], open: false, crlf: [] };
  const text = source.split("\n");
  // A trailing newline produces a final empty element; it is not a real line.
  const open = text.at(-1) !== "";
  if (!open) text.pop();
  const crlf = text.map(() => false);
  // Every line but an unterminated last one was followed by "\n", so its
  // trailing CR is the CRLF ending, not text.
  const terminated = open ? text.length - 1 : text.length;
  for (let index = 0; index < terminated; index += 1) {
    const line = text[index] ?? "";
    if (line.endsWith("\r")) {
      text[index] = line.slice(0, -1);
      crlf[index] = true;
    }
  }
  const keys = ignoreWhitespace ? text.map((line) => line.replace(/[ \t]+/g, "")) : text.slice();
  if (open && keys.length > 0) keys[keys.length - 1] = `${keys.at(-1)}${OPEN}`;
  return { text, keys, open, crlf };
}

/** A side's lines as the pane numbers them: line `n` is at `n - 1`, without its ending. */
export function sideLines(source: string | null): string[] {
  return splitSide(source ?? "").text;
}

/** The line ending a side uses; a file with both kinds is `mixed`. */
export function lineEndings(source: string | null): LineEnding {
  if (!source) return null;
  let crlf = 0;
  let lf = 0;
  for (let index = source.indexOf("\n"); index >= 0; index = source.indexOf("\n", index + 1)) {
    if (index > 0 && source.charCodeAt(index - 1) === 13) crlf += 1;
    else lf += 1;
  }
  if (crlf === 0 && lf === 0) return null;
  if (crlf === 0) return "lf";
  if (lf === 0) return "crlf";
  return "mixed";
}

export function computeDiff(
  before: string,
  after: string,
  { ignoreWhitespace = false }: DiffOptions = {},
): DiffLine[] {
  const leftSide = splitSide(before, ignoreWhitespace);
  const rightSide = splitSide(after, ignoreWhitespace);
  const left = leftSide.keys;
  const right = rightSide.keys;

  // Shared lines at either end are context whatever happens in between.
  let head = 0;
  while (head < left.length && head < right.length && left[head] === right[head]) head += 1;
  let leftEnd = left.length;
  let rightEnd = right.length;
  while (leftEnd > head && rightEnd > head && left[leftEnd - 1] === right[rightEnd - 1]) {
    leftEnd -= 1;
    rightEnd -= 1;
  }

  const lines: DiffLine[] = [];
  let i = 0;
  let j = 0;
  const leftOpen = (index: number) => leftSide.open && index === left.length - 1;
  const rightOpen = (index: number) => rightSide.open && index === right.length - 1;
  const emit = (op: Op) => {
    if (op === KEEP) {
      const line: DiffLine = {
        kind: "context",
        // The two differ only when whitespace is ignored; the file reads as it is now.
        text: rightSide.text[j] ?? "",
        oldLine: i + 1,
        newLine: j + 1,
      };
      if (leftOpen(i) && rightOpen(j)) line.noNewline = true;
      if (leftSide.crlf[i] !== rightSide.crlf[j]) line.endingChanged = true;
      if (leftSide.text[i] !== rightSide.text[j]) line.whitespaceChanged = true;
      lines.push(line);
      i += 1;
      j += 1;
    } else if (op === REMOVE) {
      const line: DiffLine = {
        kind: "removed",
        text: leftSide.text[i] ?? "",
        oldLine: i + 1,
        newLine: null,
      };
      if (leftOpen(i)) line.noNewline = true;
      lines.push(line);
      i += 1;
    } else {
      const line: DiffLine = {
        kind: "added",
        text: rightSide.text[j] ?? "",
        oldLine: null,
        newLine: j + 1,
      };
      if (rightOpen(j)) line.noNewline = true;
      lines.push(line);
      j += 1;
    }
  };

  for (let index = 0; index < head; index += 1) emit(KEEP);
  const middle = align(left.slice(head, leftEnd), right.slice(head, rightEnd));
  if (middle) {
    for (const op of middle) emit(op);
  } else {
    for (let index = head; index < leftEnd; index += 1) emit(REMOVE);
    for (let index = head; index < rightEnd; index += 1) emit(ADD);
  }
  for (let index = leftEnd; index < left.length; index += 1) emit(KEEP);
  return lines;
}

function budget(size: number): number {
  return Math.min(size, MAX_EDITS, Math.max(1, Math.floor(MAX_WORK / size)));
}

function candidates(lines: string[], other: string[]) {
  const possible = new Set(other);
  const positions: number[] = [];
  const keys = lines.filter((key, index) => {
    if (!possible.has(key)) return false;
    positions.push(index);
    return true;
  });
  return { keys, positions };
}

/** Keep the budget and the fallback in sync with fs/line_count.rs. */
function align(a: string[], b: string[]): Op[] | null {
  const n = a.length;
  const m = b.length;
  if (n === 0 || m === 0) return null;
  const max = budget(n + m);
  const quick = myers(a, b, Math.min(max, QUICK_EDITS));
  if (quick) return quick;

  // No common subsequence can use a line absent from the other side. Keep
  // every occurrence of the rest, including repeated lines and moved blocks.
  const left = candidates(a, b);
  if (left.keys.length === 0) return null;
  const right = candidates(b, left.keys);
  const size = left.keys.length + right.keys.length;
  const forced = n + m - size;
  if (forced === 0) return max <= QUICK_EDITS ? null : myers(a, b, max);
  const path = myers(left.keys, right.keys, budget(size));
  if (!path) return null;

  // Each keep consumes two lines, each edit just one. If the original
  // search could choose between matches, let it break ties as before.
  const edits = 2 * path.length - size;
  if (edits > 0 && forced + edits <= max) return myers(a, b, max);

  // Only matches anchor the result. Put all removals before additions in
  // each gap, including lines the reduced search itself skipped.
  const ops: Op[] = [];
  let i = 0;
  let j = 0;
  const gap = (endA: number, endB: number) => {
    for (; i < endA; i += 1) ops.push(REMOVE);
    for (; j < endB; j += 1) ops.push(ADD);
  };
  let x = 0;
  let y = 0;
  for (const op of path) {
    if (op === KEEP) {
      gap(left.positions[x] ?? n, right.positions[y] ?? m);
      ops.push(KEEP);
      i += 1;
      j += 1;
    }
    if (op !== ADD) x += 1;
    if (op !== REMOVE) y += 1;
  }
  gap(n, m);
  return ops;
}

/** A shortest edit script (Myers, 1986), or null past the budget. */
function myers(a: string[], b: string[], max: number): Op[] | null {
  const n = a.length;
  const m = b.length;
  if (Math.abs(n - m) > max) return null;
  const offset = max + 1;
  // v[offset + k] is the furthest x reached on diagonal k = x - y.
  const v = new Int32Array(2 * max + 3);
  // trace[d] holds diagonals -d..d after round d, for walking the path back.
  const trace: Int32Array[] = [];
  for (let d = 0; d <= max; d += 1) {
    for (let k = -d; k <= d; k += 2) {
      let x =
        k === -d || (k !== d && (v[offset + k - 1] ?? 0) < (v[offset + k + 1] ?? 0))
          ? (v[offset + k + 1] ?? 0)
          : (v[offset + k - 1] ?? 0) + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x += 1;
        y += 1;
      }
      v[offset + k] = x;
      if (x >= n && y >= m) {
        trace.push(v.slice(offset - d, offset + d + 1));
        return backtrack(trace, n, m);
      }
    }
    trace.push(v.slice(offset - d, offset + d + 1));
  }
  return null;
}

function backtrack(trace: Int32Array[], n: number, m: number): Op[] {
  const ops: Op[] = [];
  let x = n;
  let y = m;
  for (let d = trace.length - 1; d > 0; d -= 1) {
    const previous = trace[d - 1];
    const at = (k: number) => previous?.[k + d - 1] ?? 0;
    const k = x - y;
    const fromK = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
    const fromX = at(fromK);
    const fromY = fromX - fromK;
    while (x > fromX && y > fromY) {
      ops.push(KEEP);
      x -= 1;
      y -= 1;
    }
    ops.push(fromK === k + 1 ? ADD : REMOVE);
    x = fromX;
    y = fromY;
  }
  while (x > 0 && y > 0) {
    ops.push(KEEP);
    x -= 1;
    y -= 1;
  }
  return ops.reverse();
}

export function diffStats(lines: DiffLine[]): DiffStats {
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.kind === "added") added += 1;
    else if (line.kind === "removed") removed += 1;
  }
  return { added, removed };
}

/**
 * Collapses long runs of unchanged lines and labels each run the way a unified
 * diff does: `@@ -oldStart,oldCount +newStart,newCount @@ context`.
 *
 * `context` lines around a change are kept so a reviewer can see what the
 * change sits inside. Lines outside every hunk collapse into the gap between
 * two headers, which is what the reference documents show.
 */
export type DiffHunk = {
  kind: "hunk";
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  /** The nearest preceding context line, used as the trailing @@ label. */
  context: string | null;
};

export type DiffRow = DiffLine | DiffHunk;

/**
 * The hunk's trailing label, chosen the way git's default does: the nearest
 * line before the hunk, on the old side, that starts with a letter, `_` or `$`
 * (a declaration rather than an indented body line or a closing brace).
 */
function hunkContext(lines: DiffLine[], start: number): string | null {
  for (let index = start - 1; index >= 0; index -= 1) {
    const line = lines[index];
    if (!line || line.kind === "added") continue;
    if (!/^[A-Za-z_$]/.test(line.text)) continue;
    const text = line.text.trimEnd();
    return text.length > 72 ? `${text.slice(0, 71)}…` : text;
  }
  return null;
}

export function collapseDiff(lines: DiffLine[], context = 3): DiffRow[] {
  const keep = new Set<number>();
  for (let index = 0; index < lines.length; index += 1) {
    if (lines[index]?.kind === "context") continue;
    for (let offset = index - context; offset <= index + context; offset += 1) {
      if (offset >= 0 && offset < lines.length) keep.add(offset);
    }
  }

  const runs: number[][] = [];
  let run: number[] = [];
  for (let index = 0; index < lines.length; index += 1) {
    if (keep.has(index)) run.push(index);
    else if (run.length > 0) {
      runs.push(run);
      run = [];
    }
  }
  if (run.length > 0) runs.push(run);

  const rows: DiffRow[] = [];
  let lastOld = 0;
  let lastNew = 0;
  let cursor = 0;
  for (const indices of runs) {
    const firstIndex = indices[0] ?? 0;
    // Track the line numbers of the collapsed gap so the header starts where
    // the previous hunk stopped.
    for (let index = cursor; index < firstIndex; index += 1) {
      const line = lines[index];
      if (line?.oldLine != null) lastOld = line.oldLine;
      if (line?.newLine != null) lastNew = line.newLine;
    }
    let oldCount = 0;
    let newCount = 0;
    for (const index of indices) {
      const line = lines[index];
      if (line?.kind !== "added") oldCount += 1;
      if (line?.kind !== "removed") newCount += 1;
    }
    // An empty side starts at the line before the hunk, as in git: a new
    // file reads `-0,0`, a deleted one `+0,0`.
    const firstOld = indices.map((index) => lines[index]?.oldLine).find((line) => line != null);
    const firstNew = indices.map((index) => lines[index]?.newLine).find((line) => line != null);
    rows.push({
      kind: "hunk",
      oldStart: oldCount === 0 ? lastOld : (firstOld ?? lastOld + 1),
      oldCount,
      newStart: newCount === 0 ? lastNew : (firstNew ?? lastNew + 1),
      newCount,
      context: hunkContext(lines, firstIndex),
    });
    for (const index of indices) {
      const line = lines[index];
      if (!line) continue;
      rows.push(line);
      if (line.oldLine != null) lastOld = line.oldLine;
      if (line.newLine != null) lastNew = line.newLine;
    }
    cursor = (indices.at(-1) ?? 0) + 1;
  }
  return rows;
}
