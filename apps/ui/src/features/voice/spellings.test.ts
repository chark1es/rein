import { describe, expect, it } from "vitest";

import { applySpellings, formatSpellings, parseSpellings } from "./spellings";

const words = parseSpellings(
  ["TypeScript", "PostgreSQL = post gress, postgres", "rein = rain", "C++ = see plus plus"].join(
    "\n",
  ),
);

describe("applySpellings", () => {
  it("writes a word the preferred way however it was heard", () => {
    expect(applySpellings("move typescript to post gress", words)).toBe(
      "move TypeScript to PostgreSQL",
    );
    expect(applySpellings("Type script, TYPE-SCRIPT and Rain.", words)).toBe(
      "TypeScript, TypeScript and rein.",
    );
    expect(applySpellings("see plus plus or C++", words)).toBe("C++ or C++");
  });

  it("leaves longer words, paths and addresses alone", () => {
    const text = "training in src/postgres and postgres.example.com";
    expect(applySpellings(text, words)).toBe(text);
  });

  it("matches inside text that has no spaces", () => {
    expect(applySpellings("用postgres保存", words)).toBe("用PostgreSQL保存");
    expect(applySpellings("東京都へ", [{ word: "東京", heard: ["とうきょう"] }])).toBe("東京都へ");
  });

  it("never rewrites its own replacement, and the first claim wins", () => {
    const chain = parseSpellings("beta = alpha\ngamma = beta, alpha");
    expect(applySpellings("alpha beta", chain)).toBe("beta beta");
  });

  it("does nothing without spellings", () => {
    expect(applySpellings("ship it", [])).toBe("ship it");
  });
});

describe("the spellings editor", () => {
  it("reads its lines back as they were written", () => {
    const lines = "TypeScript\nPostgreSQL = post gress, postgres";
    expect(formatSpellings(parseSpellings(lines))).toBe(lines);
    expect(parseSpellings("\n  \n= only heard\nrein =")).toEqual([{ word: "rein", heard: [] }]);
  });
});
