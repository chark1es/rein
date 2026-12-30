import { describe, expect, it } from "vitest";

import {
  applyCompletion,
  type ComposerTrigger,
  continueMention,
  detectComposerTrigger,
  fileReference,
  fitPopover,
  fuzzyScore,
  insertMentionToken,
  phoneSheetGeometry,
  placePopover,
  rankCommands,
  rankEntities,
  rankFilePaths,
  splitPath,
  stepSelection,
  triggerKey,
} from "./composerMenu";

describe("@ file trigger", () => {
  it("opens at the start of the composer", () => {
    expect(detectComposerTrigger("@", 1)).toEqual({
      kind: "file",
      query: "",
      start: 0,
      end: 1,
    });
  });

  it("opens at a word boundary and carries the typed query", () => {
    expect(detectComposerTrigger("look at @src/comp", 17)).toEqual({
      kind: "file",
      query: "src/comp",
      start: 8,
      end: 17,
    });
  });

  it("does not open inside an email address", () => {
    expect(detectComposerTrigger("me@example.com", 14)).toBeNull();
  });

  it("does not open after a Unicode letter", () => {
    expect(detectComposerTrigger("café@src", 8)).toBeNull();
    // The same letter followed by a space is still a boundary.
    expect(detectComposerTrigger("café @src", 9)?.kind).toBe("file");
  });

  it("does not open after a decomposed accent", () => {
    // "e" + U+0301 is one letter to a reader even though it is two code
    // points; the combining mark keeps the @ inside the word.
    const decomposed = "e\u0301@src";
    expect(detectComposerTrigger(decomposed, decomposed.length)).toBeNull();
    const spaced = "e\u0301 @src";
    expect(detectComposerTrigger(spaced, spaced.length)?.kind).toBe("file");
  });

  it("does not open inside a word after another @", () => {
    expect(detectComposerTrigger("foo@bar", 7)).toBeNull();
  });

  it("treats any non-identifier character as a boundary", () => {
    for (const before of ["(", "[", "{", '"', "'", ",", "=", ":", "-", "@"]) {
      const value = `see ${before}@src`;
      const trigger = detectComposerTrigger(value, value.length);
      expect(trigger, `after ${before}`).toEqual({
        kind: "file",
        query: "src",
        start: 5,
        end: value.length,
      });
    }
  });

  it("keeps path characters in the query", () => {
    const value = "(see @apps/ui/src/comp-menu.ts";
    expect(detectComposerTrigger(value, value.length)?.query).toBe("apps/ui/src/comp-menu.ts");
  });

  it("replaces the whole token when the caret sits before its end", () => {
    expect(detectComposerTrigger("ask @src now", 6)).toEqual({
      kind: "file",
      query: "s",
      start: 4,
      end: 8,
    });
  });

  it("treats a newline as a boundary", () => {
    expect(detectComposerTrigger("line one\n@read", 14)?.kind).toBe("file");
  });

  it("tracks the query only up to the caret", () => {
    expect(detectComposerTrigger("ask @src/co now", 11)?.query).toBe("src/co");
  });

  it("treats a quoted mention as one token, spaces included", () => {
    const value = 'open @"src/with space';
    expect(detectComposerTrigger(value, value.length)).toEqual({
      kind: "file",
      query: "src/with space",
      start: 5,
      end: value.length,
    });
  });

  it("does not fire inside a completed quoted mention", () => {
    const value = 'see @"src/with space.ts" now';
    // The caret in the middle of the quoted path and after the closing quote.
    expect(detectComposerTrigger(value, 16)).toBeNull();
    expect(detectComposerTrigger(value, value.length)).toBeNull();
    expect(detectComposerTrigger('@"src/with space.ts"', 12)).toBeNull();
  });

  it("finds the mention being typed after a completed one", () => {
    const value = '@"a b" @"src/wi';
    expect(detectComposerTrigger(value, value.length)).toEqual({
      kind: "file",
      query: "src/wi",
      start: 7,
      end: value.length,
    });
  });

  it("completes a quoted mention without mangling it", () => {
    const value = 'open @"src/with space';
    const trigger = detectComposerTrigger(value, value.length);
    expect(trigger).not.toBeNull();
    const applied = applyCompletion(
      value,
      trigger ?? { start: 0, end: 0 },
      fileReference("src/with space.ts"),
    );
    expect(applied.value).toBe('open @"src/with space.ts" ');
    expect(applied.caret).toBe(applied.value.length);
  });

  it("never pairs quotes across a newline", () => {
    // The first line's mention never closes; the second line has a finished
    // mention. Scanning for the first line's closing quote must stop at the
    // newline instead of eating the quote that belongs to the second mention.
    const value = '@"unfinished\n@"done path"';
    const space = value.indexOf(" path");
    expect(space).toBeGreaterThan(0);
    for (const caret of [space, space + 1]) {
      expect(detectComposerTrigger(value, caret), `caret ${caret}`).toBeNull();
    }
  });

  it("still filters an unfinished mention on the first line", () => {
    const value = '@"src/with\nsecond line';
    expect(detectComposerTrigger(value, 9)).toEqual({
      kind: "file",
      query: "src/wit",
      start: 0,
      end: 10,
    });
  });
});

describe("/ command trigger", () => {
  it("opens on the first character alone", () => {
    expect(detectComposerTrigger("/", 1)).toEqual({
      kind: "command",
      query: "",
      start: 0,
      end: 1,
    });
  });

  it("filters as the first token grows", () => {
    expect(detectComposerTrigger("/term", 5)).toEqual({
      kind: "command",
      query: "term",
      start: 0,
      end: 5,
    });
  });

  it("does not open a slash later in the prompt", () => {
    expect(detectComposerTrigger("  /stop", 7)).toBeNull();
  });

  it("closes once the first token is finished", () => {
    expect(detectComposerTrigger("/stop now", 9)).toBeNull();
  });

  it("does not treat a path as a command", () => {
    expect(detectComposerTrigger("see docs/ux.md", 15)).toBeNull();
  });
});

describe("fuzzy path ranking", () => {
  const files = [
    "README.md",
    "apps/ui/src/components/Composer.tsx",
    "apps/ui/src/components/thread/Composer.tsx",
    "apps/ui/src/lib/composerMenu.ts",
    "docs/ux.md",
    "src/with space.ts",
  ];

  it("matches a path segment anywhere in the path", () => {
    expect(rankFilePaths(files, "src/comp")[0]).toContain("src/components");
  });

  it("is case-insensitive and prefers the basename", () => {
    expect(rankFilePaths(files, "readme")[0]).toBe("README.md");
    expect(rankFilePaths(files, "MENU")[0]).toBe("apps/ui/src/lib/composerMenu.ts");
  });

  it("keeps path order when the query is a scattered subsequence", () => {
    const ranked = rankFilePaths(files, "compbut");
    expect(ranked).toEqual([]);
    expect(rankFilePaths(files, "composer")).toContain("apps/ui/src/components/Composer.tsx");
  });

  it("returns an empty list when nothing matches", () => {
    expect(rankFilePaths(files, "zzzz")).toEqual([]);
  });

  it("caps the result count", () => {
    const many = Array.from({ length: 120 }, (_, index) => `src/file-${index}.ts`);
    expect(rankFilePaths(many, "file", 50)).toHaveLength(50);
  });

  it("scores exact substrings above scattered characters", () => {
    const exact = fuzzyScore("ux", "docs/ux.md");
    const scattered = fuzzyScore("ux", "src/utils/extra.tsx");
    expect(exact).not.toBeNull();
    expect(scattered).not.toBeNull();
    expect(exact ?? 0).toBeGreaterThan(scattered ?? 0);
  });
});

describe("command ranking", () => {
  const commands = [
    { label: "Stop the turn", keywords: "interrupt cancel" },
    { label: "Open the terminal", keywords: "shell" },
    { label: "New thread", keywords: "start create" },
  ];

  it("lists every command for an empty query", () => {
    expect(rankCommands(commands, "")).toEqual(commands);
  });

  it("matches the label", () => {
    expect(rankCommands(commands, "term")[0]?.label).toBe("Open the terminal");
  });

  it("matches a keyword", () => {
    expect(rankCommands(commands, "cancel")[0]?.label).toBe("Stop the turn");
  });

  it("returns an empty list when nothing matches", () => {
    expect(rankCommands(commands, "zzz")).toEqual([]);
  });
});

describe("insertion", () => {
  it("references a plain path with a leading @", () => {
    expect(fileReference("src/main.ts")).toBe("@src/main.ts");
  });

  it("quotes a path with a space", () => {
    expect(fileReference("src/with space.ts")).toBe('@"src/with space.ts"');
  });

  it("replaces the trigger and leaves a trailing space and caret", () => {
    const applied = applyCompletion("ask @src now", { start: 4, end: 8 }, "@src/main.ts");
    expect(applied.value).toBe("ask @src/main.ts now");
    expect(applied.caret).toBe(17);
  });

  it("does not double an existing space after the trigger", () => {
    const applied = applyCompletion("@src main", { start: 0, end: 4 }, "@src/main");
    expect(applied.value).toBe("@src/main main");
  });

  it("clears a command token without adding a space", () => {
    const applied = applyCompletion("/stop", { start: 0, end: 5 }, "");
    expect(applied.value).toBe("");
    expect(applied.caret).toBe(0);
  });

  it("keeps text that follows the command token", () => {
    const applied = applyCompletion("/term and more", { start: 0, end: 5 }, "");
    expect(applied.value).toBe(" and more");
  });
});

describe("mention button insertion", () => {
  it("separates both sides and leaves the caret after the @", () => {
    const applied = insertMentionToken("Review this part", 7);
    expect(applied.value).toBe("Review @ this part");
    expect(applied.caret).toBe(8);
  });

  it("does not add spaces that are already there", () => {
    expect(insertMentionToken("ask ", 4)).toEqual({ value: "ask @", caret: 5 });
    expect(insertMentionToken("", 0)).toEqual({ value: "@", caret: 1 });
  });

  it("replaces a selection as one mention token", () => {
    expect(insertMentionToken("keep this text", 5, 9)).toEqual({
      value: "keep @ text",
      caret: 6,
    });
  });
});

describe("popover placement", () => {
  const viewport = { width: 1_200, height: 800 };
  const parent = { left: 16, top: 600, width: 500, height: 96 };

  it("sits above the caret when the measured height fits", () => {
    const placement = placePopover({
      anchor: { left: 40, bottom: 80 },
      size: { width: 420, height: 320 },
      parent,
      viewport,
    });
    expect(placement).toEqual({ left: 40, bottom: 80, top: null, flipped: false });
  });

  it("clamps a measured width to the right edge", () => {
    const placement = placePopover({
      anchor: { left: 900, bottom: 80 },
      size: { width: 420, height: 320 },
      parent,
      viewport,
    });
    expect(placement.left).toBe(756);
    expect(parent.left + placement.left + 420).toBe(viewport.width - 8);
  });

  it("never leaves the left edge off screen", () => {
    const placement = placePopover({
      anchor: { left: -100, bottom: 80 },
      size: { width: 420, height: 320 },
      parent: { ...parent, left: 0 },
      viewport,
    });
    expect(placement.left).toBe(8);
  });

  it("flips below the caret when there is no room above", () => {
    const placement = placePopover({
      anchor: { left: 20, bottom: 80 },
      size: { width: 300, height: 320 },
      parent: { left: 16, top: 0, width: 500, height: 96 },
      viewport,
    });
    expect(placement.bottom).toBeNull();
    expect(placement.top).toBeGreaterThan(0);
    expect(placement.flipped).toBe(true);
  });

  it("uses the measured line height when flipping below the caret", () => {
    const size = { width: 300, height: 320 };
    const parentBox = { left: 16, top: 0, width: 500, height: 96 };
    const compact = placePopover({
      anchor: { left: 20, bottom: 80 },
      size,
      parent: parentBox,
      viewport,
      lineHeight: 14,
    });
    const roomy = placePopover({
      anchor: { left: 20, bottom: 80 },
      size,
      parent: parentBox,
      viewport,
      lineHeight: 40,
    });
    expect(roomy.top).toBeGreaterThan(compact.top ?? 0);
  });
});

describe("popover over an on-screen keyboard", () => {
  const anchor = { left: 40, bottom: 80 };

  it("keeps to the roomier side of the caret's line, no taller than it", () => {
    // The line is at y 122 to 143, in a pane that shows from 60 to 340.
    const parent = { left: 16, top: 100, height: 96 };
    const bounds = { left: 0, right: 800, top: 60, bottom: 340 };
    expect(fitPopover({ anchor, width: 420, parent, bounds })).toEqual({
      left: 40,
      bottom: null,
      top: 47,
      flipped: true,
      maxHeight: 185,
      maxWidth: 784,
    });
  });

  it("opens over the line when there is more room, up to the pane's top", () => {
    const parent = { left: 16, top: 240, height: 96 };
    const bounds = { left: 0, right: 800, top: 60, bottom: 340 };
    expect(fitPopover({ anchor, width: 420, parent, bounds })).toEqual({
      left: 40,
      bottom: 80,
      top: null,
      flipped: false,
      maxHeight: 188,
      maxWidth: 784,
    });
  });
});

describe("popover in a pane beside the sidebar", () => {
  it("stays inside a pane narrower than itself", () => {
    const placement = fitPopover({
      anchor: { left: 40, bottom: 80 },
      width: 420,
      parent: { left: 300, top: 240, height: 96 },
      bounds: { left: 288, right: 667, top: 60, bottom: 340 },
    });
    expect(placement.maxWidth).toBe(363);
    expect(300 + placement.left).toBe(296);
  });
});

describe("phone sheet geometry", () => {
  it("fits the visible space above the composer", () => {
    expect(
      phoneSheetGeometry({
        composerTop: 140,
        containerBottom: 380,
        viewportTop: 20,
        viewportHeight: 500,
        gap: 8,
      }),
    ).toEqual({ bottom: 248, maxHeight: 104, coversComposer: false });
  });

  it("stops at the visible bottom when the keyboard hides the composer", () => {
    // The composer is at 700 but the visible viewport ends at 540: the sheet's
    // bottom edge follows the keyboard, not the composer.
    expect(
      phoneSheetGeometry({ composerTop: 700, containerBottom: 796, viewportHeight: 540 }),
    ).toEqual({ bottom: 264, maxHeight: 524, coversComposer: false });
  });

  it("covers the composer when the header and a row do not fit above", () => {
    // 9 px above the composer cannot hold the header and one row, so the sheet
    // spans the visible viewport instead of collapsing to nothing.
    expect(
      phoneSheetGeometry({ composerTop: 9, containerBottom: 105, viewportHeight: 540 }),
    ).toEqual({ bottom: -435, maxHeight: 540, coversComposer: true });
  });
});

describe("menu helpers", () => {
  it("wraps the highlight in both directions", () => {
    expect(stepSelection(0, 3, -1)).toBe(2);
    expect(stepSelection(2, 3, 1)).toBe(0);
    expect(stepSelection(0, 0, 1)).toBe(0);
  });

  it("splits a path into a dim directory and a name", () => {
    expect(splitPath("apps/ui/src/Composer.tsx")).toEqual({
      directory: "apps/ui/src/",
      name: "Composer.tsx",
    });
    expect(splitPath("README.md")).toEqual({ directory: "", name: "README.md" });
  });

  it("identifies a dismissed trigger by kind and start", () => {
    expect(triggerKey({ kind: "file", query: "src", start: 4, end: 7 })).toBe("file:4");
  });
});

describe("the # pull request trigger", () => {
  it("opens at the start of a word", () => {
    expect(detectComposerTrigger("#", 1)).toEqual({ kind: "pr", query: "", start: 0, end: 1 });
    expect(detectComposerTrigger("see #42", 7)).toEqual({
      kind: "pr",
      query: "42",
      start: 4,
      end: 7,
    });
    expect(detectComposerTrigger("fix (#1", 7)?.kind).toBe("pr");
  });

  it("leaves a # inside a word or a heading's second mark alone", () => {
    expect(detectComposerTrigger("a#b", 3)).toBeNull();
    expect(detectComposerTrigger("##", 2)).toBeNull();
    expect(detectComposerTrigger("# Title", 7)).toBeNull();
  });
});

describe("rankEntities", () => {
  const items = [
    { label: "Fix login redirect", keywords: "api claude_code" },
    { label: "Billing retries", keywords: "billing codex" },
    { label: "Login page copy", keywords: "web" },
  ];
  it("needs every word, preferring label matches at a word start", () => {
    expect(rankEntities(items, "login", 5).map((item) => item.label)).toEqual([
      "Login page copy",
      "Fix login redirect",
    ]);
    expect(rankEntities(items, "login api", 5).map((item) => item.label)).toEqual([
      "Fix login redirect",
    ]);
    expect(rankEntities(items, "lgn", 5)).toEqual([]);
  });
  it("keeps the given order with nothing typed, capped", () => {
    expect(rankEntities(items, "  ", 2).map((item) => item.label)).toEqual([
      "Fix login redirect",
      "Billing retries",
    ]);
  });
});

describe("text that only looks like a trigger", () => {
  const at = (value: string) => detectComposerTrigger(value, value.length);

  it("opens nothing in inline code, and opens again after it", () => {
    expect(at("use `@Input")).toBeNull();
    expect(at('use `@"some file')).toBeNull();
    expect(at("`x` and ``a ` @na")).toBeNull();
    expect(at("use `@Input` on @src")).toMatchObject({ kind: "file", query: "src" });
  });

  it("is not turned off by a stray backtick", () => {
    expect(at("a ` b @src")).toMatchObject({ query: "src" });
    expect(at("don`t @src")).toMatchObject({ query: "src" });
    expect(at("an `open line\n@src")).toMatchObject({ query: "src" });
  });

  it("opens nothing in a fenced block until it is closed", () => {
    expect(at("```c\n#include")).toBeNull();
    expect(at("~~~\n```\n@name")).toBeNull();
    expect(at("```\n@name\n```\n@src")).toMatchObject({ query: "src" });
    expect(at("````\n```\n@name")).toBeNull();
  });

  it("leaves a finished reference to a line alone", () => {
    for (const reference of ["@app.ts:42", "@app.ts:42.", "@src/app.ts:4:2)", "@src/Makefile:7,"]) {
      expect(at(`see ${reference}`), reference).toBeNull();
    }
    expect(at("@app.ts")).not.toBeNull();
    expect(at("@qwen2.5:7")).not.toBeNull();
  });

  it("reads a first word that is a path as text, wherever the caret is", () => {
    expect(detectComposerTrigger("/etc/hosts", 10)).toBeNull();
    expect(detectComposerTrigger("/etc/hosts", 3)).toBeNull();
    expect(at("// a comment")).toBeNull();
    expect(at("/review")).toMatchObject({ kind: "command", query: "review" });
    // A path after the command is its argument.
    expect(detectComposerTrigger("/review src/a.ts", 4)).toMatchObject({ kind: "command" });
  });
});

describe("a mention that goes on past a space", () => {
  const open: ComposerTrigger = { kind: "file", query: "docs/Release", start: 4, end: 17 };
  const value = "see @docs/Release No";

  it("goes on while a name has these words, up to the caret", () => {
    expect(continueMention(value, value.length, open, () => true)).toEqual({
      kind: "file",
      query: "docs/Release No",
      start: 4,
      end: value.length,
    });
    expect(continueMention(value, value.length, open, () => false)).toBeNull();
  });

  it("ends at a line break, inside a word, and without an open mention", () => {
    const yes = () => true;
    expect(continueMention("see @docs/Release\nNo", 20, open, yes)).toBeNull();
    expect(continueMention(value, value.length - 1, open, yes)).toBeNull();
    expect(continueMention(value, value.length, null, yes)).toBeNull();
    // `meet @ 5`: nothing was typed before the space.
    expect(continueMention("see @ 5", 7, { ...open, query: "" }, yes)).toBeNull();
  });
});

describe("spellings of one name", () => {
  const composed = "docs/デザイン.md";
  const stored = composed.normalize("NFD");

  it("finds a name however its marks are stored, and returns it as it is", () => {
    expect(stored).not.toBe(composed);
    expect(rankFilePaths([stored], "デザ")).toEqual([stored]);
    expect(rankFilePaths([composed], "デザ".normalize("NFD"))).toEqual([composed]);
    expect(rankEntities([{ label: "스킬".normalize("NFD") }], "스킬", 5)).toHaveLength(1);
    // Voiced and plain kana are two letters.
    expect(rankFilePaths(["ガ.md"], "カ")).toEqual([]);
  });

  it("puts the name spelled as typed first", () => {
    expect(rankFilePaths(["resume.md", "résumé.md"], "résumé")[0]).toBe("résumé.md");
    expect(rankFilePaths(["résumé.md", "resume.md"], "resume")[0]).toBe("resume.md");
  });
});
