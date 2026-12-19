import { codeToHtml } from "shiki";
import { describe, expect, it } from "vitest";
import { CODE_TOKEN_COLORS, HIGHLIGHT_BATCH_LINES, highlightCode } from "./codeTheme";
import { contrast, parseColor } from "./color";
import {
  BUILT_IN_THEMES,
  type Mode,
  paletteTokens,
  READABLE_PAIRS,
  TEXT_FLOOR,
  type Tokens,
} from "./palette";
import { type CustomTheme, type PaletteId, paletteCodeTheme } from "./themeIds";

// Every kind of token Shiki colours in a short TypeScript file.
const CODE = [
  "// a comment",
  'import { readFile } from "node:fs/promises";',
  "export async function load(path: string, size = 42): Promise<string> {",
  // biome-ignore lint/suspicious/noTemplateCurlyInString: a template literal in the sample code
  "  const text = `${path}:${size}`;",
  '  return (await readFile(text, "utf8")).trim() ?? null;',
  "}",
  "class Cache extends Map<string, number> { #hits = true; }",
].join("\n");

/**
 * The colour each text span is painted in, as the browser would resolve it:
 * a literal hex, or a CSS variable with its fallback token from the theme.
 * The block's own background is left out: globals.css makes it transparent
 * over `--bg-sunk`.
 */
function renderedColors(html: string, tokens: Tokens): string[] {
  const out = new Set<string>();
  for (const match of html.matchAll(/<span style="([^"]*)"/g)) {
    const color = /(?:^|;)color:([^;]+)/.exec(match[1] as string)?.[1]?.trim();
    if (!color) continue;
    const fallback = /^var\(--[\w-]+,\s*var\(--([\w-]+)\)\)$/.exec(color);
    out.add(fallback ? tokens[fallback[1] as keyof Tokens] : color);
  }
  return [...out];
}

async function weakestCodeColor(id: PaletteId, mode: Mode, custom: CustomTheme | null) {
  const tokens = paletteTokens(id, mode, custom);
  if (!tokens) throw new Error("no tokens");
  const sunk = parseColor(tokens["bg-sunk"]);
  if (!sunk) throw new Error("no sunk surface");
  const html = (await highlightCode(CODE, "ts", paletteCodeTheme(id, mode))) ?? "";
  const colors = renderedColors(html, tokens);
  expect(colors.length).toBeGreaterThan(3);
  let worst = { color: "", ratio: 21 };
  for (const color of colors) {
    const parsed = parseColor(color);
    if (!parsed) throw new Error(`unresolved colour ${color}`);
    const ratio = contrast(parsed, sunk);
    if (ratio < worst.ratio) worst = { color, ratio };
  }
  return worst;
}

describe("code blocks read on the theme's own surface (council r2)", () => {
  it("paints a mid-grey custom theme's code in its lifted syntax colours", async () => {
    const seeds = { bg: "#666666", side: "#666666", fg: "#ffffff", accent: "#9fc5ff" };
    const custom: CustomTheme = { name: "Grey", light: seeds, dark: seeds };
    for (const mode of ["light", "dark"] as const) {
      const worst = await weakestCodeColor("custom", mode, custom);
      expect(worst.ratio, `${mode} ${worst.color}`).toBeGreaterThanOrEqual(TEXT_FLOOR);
    }
  }, 30_000);

  it("keeps every built-in other than Quiet readable, fixed theme or not", async () => {
    for (const theme of BUILT_IN_THEMES) {
      if (!theme.modes) continue;
      for (const mode of ["light", "dark"] as const) {
        const worst = await weakestCodeColor(theme.id, mode, null);
        expect(worst.ratio, `${theme.id} ${mode} ${worst.color}`).toBeGreaterThanOrEqual(
          TEXT_FLOOR,
        );
      }
    }
  }, 30_000);

  it("falls back only to tokens the theme keeps readable on the code surface", () => {
    for (const [name, token] of Object.entries(CODE_TOKEN_COLORS)) {
      if (name === "background") continue;
      const pair = READABLE_PAIRS.find(([text]) => text === token);
      expect(pair?.[1], `${name} → ${token}`).toContain("bg-sunk");
      expect(pair?.[2], name).toBe(TEXT_FLOOR);
    }
  });
});

describe("highlighting a long block", () => {
  // A block comment and a template literal that run across the batch
  // boundaries, so a batch that forgot the grammar's state would colour them
  // as code.
  const longCode = () => {
    const lines: string[] = [];
    for (let index = 0; lines.length < HIGHLIGHT_BATCH_LINES * 2 + 40; index += 1) {
      lines.push(`const value${index} = ${index} + "text"; // note ${index}`);
      if (lines.length === HIGHLIGHT_BATCH_LINES - 2)
        lines.push("/* a comment", "that spans", "batches */");
      if (lines.length === HIGHLIGHT_BATCH_LINES * 2 - 1)
        lines.push("const t = `open", "still a string`;");
    }
    return lines.join("\n");
  };

  it("colours it in batches exactly as one pass would", async () => {
    const code = longCode();
    const whole = await codeToHtml(code, { lang: "ts", theme: "github-dark" });
    expect(await highlightCode(code, "ts", "github-dark")).toBe(whole);
  }, 30_000);

  it("stops between batches once its block is gone", async () => {
    let batches = 0;
    const output = await highlightCode(longCode(), "ts", "github-dark", () => {
      batches += 1;
      return batches > 1;
    });
    expect(output).toBeNull();
    expect(batches).toBe(2);
  }, 30_000);
});
