/**
 * A command's output as a terminal would leave it, for a tool call's detail.
 *
 * A command that forces colour writes escape sequences, and one that draws
 * progress writes each frame over the last with `\r`, backspaces or by moving
 * the cursor up. This keeps what the person would see at the end: the last
 * frame, in the text's own colours. It is not a terminal: it knows the moves
 * progress bars use and SGR colours, and drops every other sequence. Columns
 * count UTF-16 units, so a wide character redrawn in place may be off by one.
 */

/** The hues a run of text can have; each is a class in `quiet.css`. */
export type AnsiHue = "red" | "green" | "yellow" | "blue" | "magenta" | "cyan";

export type AnsiRun = {
  text: string;
  hue: AnsiHue | null;
  bold: boolean;
  dim: boolean;
};

export type AnsiOutput = {
  /** The output with nothing but its text: what is copied and searched. */
  text: string;
  /** The same text in runs of one style, or null when nothing is styled. */
  runs: AnsiRun[] | null;
};

type Style = Omit<AnsiRun, "text">;
/** Grey is its own colour here, so a reset of the colour ends it; it reads as dim text. */
type Ink = AnsiHue | "grey" | null;
type Pen = { fg: Ink; bg: Ink; bold: boolean; dim: boolean };
type Line = { runs: AnsiRun[]; length: number };

/** Past this many runs the text is shown plain rather than as that many elements. */
const MAX_RUNS = 5_000;
/** Farthest a sequence may move the cursor: past any real window. */
const MAX_MOVE = 1_000;

const HUES: readonly (AnsiHue | null)[] = [
  null,
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  null,
];
const PLAIN: Style = { hue: null, bold: false, dim: false };
const RESET: Pen = { fg: null, bg: null, bold: false, dim: false };

/** The nearest hue of a colour outside the sixteen; none for a grey. */
function hueOf(red: number, green: number, blue: number): AnsiHue | null {
  const high = Math.max(red, green, blue);
  const spread = high - Math.min(red, green, blue);
  if (spread < 48) return null;
  const turn =
    high === red
      ? ((green - blue) / spread + 6) % 6
      : high === green
        ? (blue - red) / spread + 2
        : (red - green) / spread + 4;
  const wheel = ["red", "yellow", "green", "cyan", "blue", "magenta"] as const;
  return wheel[Math.round(turn) % 6] ?? null;
}

/** The hue of a colour in the 256 palette. */
function paletteHue(index: number): Ink {
  if (index === 8) return "grey";
  if (index < 16) return HUES[index % 8] ?? null;
  if (index > 231) return null;
  const level = (step: number) => (step === 0 ? 0 : 55 + step * 40);
  const cube = index - 16;
  return hueOf(level(Math.floor(cube / 36)), level(Math.floor(cube / 6) % 6), level(cube % 6));
}

/** `pen` after an SGR sequence's `codes`. */
function drawnWith(pen: Pen, codes: number[]): Pen {
  const next = { ...pen };
  for (let i = 0; i < codes.length; i += 1) {
    const code = codes[i] ?? 0;
    if (code === 0) Object.assign(next, RESET);
    else if (code === 1) next.bold = true;
    else if (code === 2) next.dim = true;
    else if (code === 22) next.bold = next.dim = false;
    else if (code === 39) next.fg = null;
    else if (code === 49) next.bg = null;
    else if (code === 38 || code === 48 || code === 58) {
      const rgb = codes[i + 1] === 2;
      const hue = rgb
        ? hueOf(codes[i + 2] ?? 0, codes[i + 3] ?? 0, codes[i + 4] ?? 0)
        : paletteHue(codes[i + 2] ?? 0);
      if (code === 38) next.fg = hue;
      else if (code === 48) next.bg = hue;
      i += rgb ? 4 : 2;
    } else if ((code >= 30 && code <= 37) || (code >= 90 && code <= 97)) {
      next.fg = code === 90 ? "grey" : (HUES[code % 10] ?? null);
    } else if ((code >= 40 && code <= 47) || (code >= 100 && code <= 107)) {
      next.bg = HUES[code % 10] ?? null;
    }
  }
  return next;
}

/**
 * How `pen` reads on rein's ground. A badge (black on green) shows its
 * ground's hue as the text's: a filled block would fight the page.
 */
function styleOf(pen: Pen): Style {
  const ink = pen.fg ?? pen.bg;
  if (ink === "grey") return { hue: null, bold: pen.bold, dim: true };
  return { hue: ink, bold: pen.bold, dim: pen.dim };
}

function sameStyle(a: Style, b: Style): boolean {
  return a.hue === b.hue && a.bold === b.bold && a.dim === b.dim;
}

function append(runs: AnsiRun[], text: string, style: Style): void {
  if (!text) return;
  const last = runs[runs.length - 1];
  if (last && sameStyle(last, style)) last.text += text;
  else runs.push({ text, hue: style.hue, bold: style.bold, dim: style.dim });
}

/** The part of `line` from column `from` up to `to`. */
function cut(line: Line, from: number, to: number): AnsiRun[] {
  const runs: AnsiRun[] = [];
  let at = 0;
  for (const run of line.runs) {
    append(runs, run.text.slice(Math.max(0, from - at), Math.max(0, to - at)), run);
    at += run.text.length;
    if (at >= to) break;
  }
  return runs;
}

/** Writes `text` over `line` at `column`, padding a line that is shorter. */
function write(line: Line, column: number, text: string, style: Style): void {
  if (column > line.length) {
    append(line.runs, " ".repeat(column - line.length), PLAIN);
    line.length = column;
  }
  const end = column + text.length;
  if (column === line.length) {
    append(line.runs, text, style);
    line.length = end;
    return;
  }
  const runs = cut(line, 0, column);
  append(runs, text, style);
  for (const run of cut(line, end, line.length)) append(runs, run.text, run);
  line.runs = runs;
  line.length = Math.max(line.length, end);
}

function truncate(line: Line, column: number): void {
  if (column >= line.length) return;
  line.runs = cut(line, 0, column);
  line.length = column;
}

/**
 * One escape sequence: CSI with its parameters and final byte; a string (OSC,
 * DCS, APC, PM, SOS) up to its end, or to the end of its line when it has
 * none; or a short one. A sequence the output stops inside is dropped too:
 * the rest of it is still on its way.
 */
const SEQUENCE =
  // biome-ignore lint/suspicious/noControlCharactersInRegex: escape sequences are control characters
  /\x1b(?:\[([0-?]*)[ -/]*([@-~]?)|[\]PX^_][^\x07\x1b\n]*(?:\x07|\x1b\\)?|[ -/]*[0-~]?)/y;
/** Text up to the next control character; a tab is text. */
// biome-ignore lint/suspicious/noControlCharactersInRegex: as above
const TEXT = /[^\x00-\x08\x0a-\x1f\x7f]+/y;
// biome-ignore lint/suspicious/noControlCharactersInRegex: as above
const NEEDS_FOLDING = /[\x1b\r\x08]/;

/** `raw` as a terminal would leave it. */
export function ansiOutput(raw: string): AnsiOutput {
  const source = raw.includes("\r\n") ? raw.replace(/\r+\n/g, "\n") : raw;
  // Nearly every output: nothing to do, whatever its size.
  if (!NEEDS_FOLDING.test(source)) return { text: source, runs: null };

  const lines: Line[] = [{ runs: [], length: 0 }];
  let row = 0;
  let column = 0;
  let pen = RESET;
  let style = PLAIN;
  const line = (): Line => {
    while (lines.length <= row) lines.push({ runs: [], length: 0 });
    return lines[row] as Line;
  };

  const control = (parameters: string, final: string) => {
    // `4:3` is one code, a curly underline; a colour's parts are codes of their own.
    const codes = parameters
      .replace(/\b4:\d/g, "4")
      .split(/[;:]/)
      .map((code) => Number.parseInt(code, 10) || 0);
    const first = codes[0] ?? 0;
    const move = Math.min(Math.max(first, 1), MAX_MOVE);
    switch (final) {
      case "m":
        // `ESC [ > 4 m` and the like set keyboard modes, not colours.
        if (/^[<-?]/.test(parameters)) return;
        pen = drawnWith(pen, codes);
        style = styleOf(pen);
        return;
      case "A":
      case "F":
        row = Math.max(0, row - move);
        if (final === "F") column = 0;
        return;
      case "B":
      case "E":
        row = Math.min(lines.length - 1, row + move);
        if (final === "E") column = 0;
        return;
      case "C":
        column += move;
        return;
      case "D":
        column = Math.max(0, column - move);
        return;
      case "G":
        column = move - 1;
        return;
      case "K":
        if (first === 0) truncate(line(), column);
        else if (first === 1) write(line(), 0, " ".repeat(column), PLAIN);
        else truncate(line(), 0);
        return;
      case "J":
        // Clearing the whole screen is left out: what came before still ran.
        if (first !== 0) return;
        truncate(line(), column);
        lines.length = row + 1;
        return;
      default:
        return;
    }
  };

  for (let at = 0; at < source.length; ) {
    TEXT.lastIndex = at;
    const text = TEXT.exec(source)?.[0];
    if (text) {
      write(line(), column, text, style);
      column += text.length;
      at += text.length;
      continue;
    }
    const char = source[at];
    if (char === "\x1b") {
      SEQUENCE.lastIndex = at;
      const sequence = SEQUENCE.exec(source);
      if (sequence?.[2]) control(sequence[1] ?? "", sequence[2]);
      at += sequence?.[0].length ?? 1;
      continue;
    }
    if (char === "\n") {
      row += 1;
      column = 0;
      line();
    } else if (char === "\r") column = 0;
    else if (char === "\b") column = Math.max(0, column - 1);
    at += 1;
  }

  const runs: AnsiRun[] = [];
  lines.forEach((one, index) => {
    // A line break takes the style before it, so it never splits a run.
    if (index > 0) append(runs, "\n", runs[runs.length - 1] ?? PLAIN);
    for (const run of one.runs) append(runs, run.text, run);
  });
  const text = runs.map((run) => run.text).join("");
  const styled = runs.length <= MAX_RUNS && runs.some((run) => !sameStyle(run, PLAIN));
  return { text, runs: styled ? runs : null };
}

/** Only the text of `raw`, as {@link ansiOutput} leaves it. */
export function plainOutput(raw: string): string {
  return ansiOutput(raw).text;
}
