import { describe, expect, it } from "vitest";
import { type AnsiHue, ansiOutput, plainOutput } from "./ansiOutput";

const ESC = "\x1b";

/** The styled runs, as `hue/bold/dim:text`. */
function styled(raw: string): string[] {
  return (ansiOutput(raw).runs ?? [])
    .filter((run) => run.hue || run.bold || run.dim)
    .map((run) => {
      const marks = [run.hue, run.bold && "bold", run.dim && "dim"].filter(Boolean).join("+");
      return `${marks}:${run.text.replace(/\n/g, "")}`;
    });
}

describe("a command's output", () => {
  it("is left alone when it has nothing to fold", () => {
    const plain = "a\n\tb\n".repeat(200_000);
    const result = ansiOutput(plain);
    expect(result.text).toBe(plain);
    expect(result.runs).toBeNull();
    expect(plainOutput("one\r\ntwo\r\n")).toBe("one\ntwo\n");
    expect(plainOutput("")).toBe("");
  });

  it("shows a test run's colours and none of its codes", () => {
    const raw = ` ${ESC}[32m✓${ESC}[39m src/a.test.ts ${ESC}[2m(${ESC}[22m${ESC}[2m3 tests${ESC}[22m${ESC}[2m)${ESC}[22m\n ${ESC}[31m❯${ESC}[39m b\n`;
    expect(plainOutput(raw)).toBe(" ✓ src/a.test.ts (3 tests)\n ❯ b\n");
    expect(styled(raw)).toEqual(["green:✓", "dim:(3 tests)", "red:❯"]);
  });

  it("reads cargo's bold colours, resets and greys", () => {
    const raw = `${ESC}[0m${ESC}[1m${ESC}[38;5;9merror${ESC}[0m${ESC}[1m: no${ESC}[0m ${ESC}[90mgrey${ESC}[39m x`;
    expect(styled(raw)).toEqual(["red+bold:error", "bold:: no", "dim:grey"]);
    expect(plainOutput(raw)).toBe("error: no grey x");
  });

  it("gives a badge its ground's hue, and any other colour its nearest one", () => {
    expect(styled(`${ESC}[30;42m PASS ${ESC}[0m`)).toEqual(["green: PASS "]);
    const rgb = (color: string) => styled(`${ESC}[38;2;${color}mx`);
    const nearest: [string, AnsiHue][] = [
      ["250;80;60", "red"],
      ["230;200;20", "yellow"],
      ["40;200;90", "green"],
      ["20;190;200", "cyan"],
      ["60;90;240", "blue"],
      ["200;60;200", "magenta"],
    ];
    for (const [color, hue] of nearest) expect(rgb(color), color).toEqual([`${hue}:x`]);
    expect(rgb("200;200;205")).toEqual([]);
    expect(styled(`${ESC}[38;5;208mx`)).toEqual(["yellow:x"]);
    expect(styled(`${ESC}[58;2;1;2;3;4:3mx`)).toEqual([]);
  });

  it("keeps the last frame of a progress bar", () => {
    expect(plainOutput("10%\r50%\r100% done\nnext")).toBe("100% done\nnext");
    // A shorter frame leaves the end of the longer one, as a terminal does.
    expect(plainOutput("loading\rok")).toBe("okading");
    expect(plainOutput(`loading\r${ESC}[Kok`)).toBe("ok");
    expect(plainOutput(`loading${ESC}[2K\rok`)).toBe("ok");
    expect(plainOutput("| \b\b/ \b\bdone")).toBe("done");
  });

  it("moves to a tab stop in a redrawn line, and leaves what it passes", () => {
    expect(plainOutput("lint:   FAIL\r\tPASS\n")).toBe("lint:   PASS\n");
    expect(plainOutput("lint:\tFAIL\r\tPASS\n")).toBe("lint:   PASS\n");
    expect(plainOutput("a\tb\tc\r\t\tC")).toBe("a       b       C");
    // Past the end of the line, a tab is room for what follows it, or nothing.
    expect(plainOutput("ab\rAB\tC")).toBe("AB      C");
    expect(plainOutput("ab\r\t")).toBe("ab");
    expect(plainOutput(`a\tb\r\t${ESC}[Kc`)).toBe("a       c");
    expect(styled(`lint:   ${ESC}[31mFAIL${ESC}[39m\r\t${ESC}[32mPASS${ESC}[39m`)).toEqual([
      "green:PASS",
    ]);
  });

  it("keeps the tabs of a line written once", () => {
    const row = "name\tsize\tkind\n";
    expect(plainOutput(`10%\r50%\n${row}`)).toBe(`50%\n${row}`);
    expect(plainOutput(`${ESC}[32mok${ESC}[39m\t1\t2\r\n`)).toBe("ok\t1\t2\n");
  });

  it("redraws a long row of tabs in one pass over it", () => {
    const cells = 20_000;
    const row = (cell: string) => Array.from({ length: cells }, () => cell).join("\t");
    const { text } = ansiOutput(`${row("old")}\r${row("new")}`);
    expect(text.length).toBe((cells - 1) * 8 + 3);
    expect(text).not.toContain("old");
  });

  it("follows a block redrawn in place", () => {
    const frame = (n: number) => `a ${n}\nb ${n}\n`;
    const up = `${ESC}[2A${ESC}[0J`;
    expect(plainOutput(`start\n${frame(1)}${up}${frame(2)}${up}${frame(3)}end`)).toBe(
      "start\na 3\nb 3\nend",
    );
    expect(plainOutput(`one\ntwo${ESC}[1A${ESC}[1GONE${ESC}[1B\r2`)).toBe("ONE\n2wo");
  });

  it("drops every other sequence, whole", () => {
    const link = `${ESC}]8;;https://example.com${ESC}\\docs${ESC}]8;;${ESC}\\`;
    expect(plainOutput(`see ${link}.`)).toBe("see docs.");
    expect(plainOutput(`${ESC}]0;title\x07${ESC}[?25l${ESC}(B${ESC}=${ESC}[>4mhi\x07`)).toBe("hi");
    // Clearing the screen does not take back what already ran.
    expect(plainOutput(`before\n${ESC}[2J${ESC}[Hafter`)).toBe("before\nafter");
    // A title nobody ended costs its own line, not the rest of the output.
    expect(plainOutput(`${ESC}]0;title\nnext`)).toBe("\nnext");
  });

  it("shows nothing of a sequence still arriving", () => {
    const raw = `ok ${ESC}[38;5;10mgo`;
    for (let end = 3; end <= raw.length; end += 1) {
      expect("ok go".startsWith(plainOutput(raw.slice(0, end))), String(end)).toBe(true);
    }
  });

  it("stays bounded whatever a sequence asks for", () => {
    expect(plainOutput(`${ESC}[999999999Cx`).length).toBeLessThanOrEqual(1_001);
    expect(plainOutput(`a${ESC}[999999999B${ESC}[999999999Ab`)).toBe("ab");
    const speckled = Array.from({ length: 6_000 }, (_, i) => `${ESC}[3${(i % 2) + 1}mx`).join("");
    const result = ansiOutput(speckled);
    expect(result.runs).toBeNull();
    expect(result.text).toBe("x".repeat(6_000));
  });
});
