import { LanguageDescription } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { describe, expect, it } from "vitest";

import { renderTokens } from "./highlight";
import { tokenizeSide } from "./highlightGrammar";

async function language(file: string) {
  const description = LanguageDescription.matchFilename(languages, file);
  if (!description) throw new Error(`no grammar for ${file}`);
  return (await description.load()).language;
}

/** The text of every token on a line that carries `className`. */
function runs(text: string, tokens: ReturnType<typeof tokenizeSide>[number], className: string) {
  return tokens
    .filter((token) => token.className.split(" ").includes(className))
    .map((token) => text.slice(token.from, token.to));
}

describe("diff syntax colour", () => {
  it("reads Rust with Rust's grammar, so a lifetime is not a string", async () => {
    const rust = await language("lib.rs");
    const line = "fn first<'a>(items: &'a [String]) -> &'a str {";
    const [tokens = []] = tokenizeSide(rust, `${line}\n}\n`);
    expect(runs(line, tokens, "q-ss")).toEqual([]);
    expect(runs(line, tokens, "q-sk")).toContain("fn");
  });

  it("colours Python's # comments and leaves Markdown prose plain", async () => {
    const python = await language("tool.py");
    const [comment = []] = tokenizeSide(python, "# it's a note\n");
    expect(runs("# it's a note", comment, "q-sc")).toEqual(["# it's a note"]);

    const markdown = await language("README.md");
    const prose = "It's done and we don't ship it.";
    const tokens = tokenizeSide(markdown, `# Notes\n\n${prose}\n`);
    expect(runs(prose, tokens[2] ?? [], "q-ss")).toEqual([]);
  });

  it("keeps each line's tokens on that line, and drops the CR of a CRLF file", async () => {
    const ts = await language("a.ts");
    const tokens = tokenizeSide(ts, "const a = 1;\r\n// two\r\n");
    expect(tokens).toHaveLength(3);
    expect(runs("// two", tokens[1] ?? [], "q-sc")).toEqual(["// two"]);
    // A token never reaches past the visible text.
    const nodes = renderTokens("// two", tokens[1]);
    expect(Array.isArray(nodes) ? nodes.length : 0).toBe(1);
  });

  it("renders plain text when there are no tokens", () => {
    expect(renderTokens("plain", undefined)).toBe("plain");
    expect(renderTokens("plain", [])).toBe("plain");
  });
});
