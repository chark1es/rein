import { describe, expect, it } from "vitest";

import { speakableText, spokenLanguage, spokenPieces } from "./speakable";

describe("speakableText", () => {
  it("says the words, not the Markdown", () => {
    const reply = [
      "## What changed",
      "",
      "I **fixed** the `retry` loop in [client.ts](/src/client.ts#L4).",
      "",
      "- [x] kept `snake_case_names` as they are",
      "1. See https://www.example.com/a/b?c=d",
      "> *quoted*",
    ].join("\n");
    expect(speakableText(reply)).toBe(
      [
        "What changed",
        "I fixed the retry loop in client.ts.",
        "kept snake_case_names as they are",
        "1. See example.com",
        "quoted",
      ].join("\n"),
    );
  });

  it("leaves out code blocks, math and images", () => {
    expect(speakableText("Run this:\n```sh\nrm -rf target\n```\nThen restart.")).toBe(
      "Run this:\nThen restart.",
    );
    expect(speakableText("```ts\nconst a = 1;")).toBe("");
    expect(speakableText("So $$x^2$$ holds ![chart](c.png)")).toBe("So holds");
  });

  it("reads a table row by row", () => {
    expect(speakableText("| Name | Size |\n| --- | ---: |\n| a.ts | 4 KB |")).toBe(
      "Name, Size\na.ts, 4 KB",
    );
  });
});

describe("spokenPieces", () => {
  it("cuts between sentences and keeps every word", () => {
    const pieces = spokenPieces("One two. Three four. Five.", 12);
    expect(pieces).toEqual(["One two.", "Three four.", "Five."]);
    expect(spokenPieces("直した。動く。", 4)).toEqual(["直した。", "動く。"]);
  });

  it("cuts a sentence longer than one piece at a space", () => {
    const text = "word ".repeat(100).trim();
    const pieces = spokenPieces(text, 50);
    expect(pieces.every((piece) => piece.length <= 50)).toBe(true);
    expect(pieces.join(" ")).toBe(text);
  });
});

describe("spokenLanguage", () => {
  it("goes by the script, then the app's language", () => {
    expect(spokenLanguage("テストを直した", "en")).toBe("ja");
    expect(spokenLanguage("修复了测试", "en")).toBe("zh-CN");
    expect(spokenLanguage("Fixed the test", "ja")).toBe("en");
    expect(spokenLanguage("Prueba arreglada", "es")).toBe("es");
  });
});
