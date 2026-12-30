import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Where scrollbars take room, a centred column slides half a bar sideways the
 * moment its content passes the fold, and a list's rows change width. So the
 * scrollers below keep the bar's room at all times (`scrollbar-gutter`), and
 * what sits beside them gives the same room back through `--bar-room`.
 */
const css = ["./quiet.css", "./projectDialogs.css"]
  .map((sheet) => readFileSync(new URL(sheet, import.meta.url), "utf8"))
  .join("\n")
  .replace(/\/\*[\s\S]*?\*\//g, "");

/** The declarations of the first rule whose selector is exactly `selector`. */
function rule(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const found = css.match(new RegExp(`(?:^|[}\\n])\\s*${escaped}\\s*\\{([^}]*)\\}`));
  expect(found, `${selector} has a rule of its own`).not.toBeNull();
  return found?.[1] ?? "";
}

describe("scrollbar gutters", () => {
  it.each([".q-stream", ".q-page", ".q-draft-stage"])(
    "%s keeps the bar's room on both sides of its centred column",
    (selector) => {
      expect(rule(selector)).toMatch(/scrollbar-gutter:\s*stable both-edges/);
    },
  );

  it.each([".q-side-list", ".q-git-changes"])("%s keeps the bar's room", (selector) => {
    expect(rule(selector)).toMatch(/scrollbar-gutter:\s*stable;/);
  });

  it("gives the room back, so the stream lines up with the composer", () => {
    // .q-col is the dock's column too; only the stream's sits between gutters.
    expect(rule(".q-stream .q-col")).toContain("max-width: calc(784px - 2 * var(--bar-room))");
    expect(rule(".q-stream .q-col")).toContain("padding-inline: calc(32px - var(--bar-room))");
    expect(rule(".q-vrow")).toContain("left: calc(32px - var(--bar-room))");
    expect(rule(".q-vrow")).toContain("right: calc(32px - var(--bar-room))");
    expect(rule(".q-col")).not.toContain("--bar-room");
  });

  it("reserves nothing where the bar is hidden", () => {
    const hidden = [...css.matchAll(/([^{}]+)\{([^{}]*scrollbar-width:\s*none[^{}]*)\}/g)];
    expect(hidden.length).toBeGreaterThan(0);
    for (const [, selector, body] of hidden) {
      expect(body, selector?.trim()).not.toContain("scrollbar-gutter");
    }
  });
});
