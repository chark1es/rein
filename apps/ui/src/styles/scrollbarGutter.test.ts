import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Where scrollbars take room, a centred column slides half a bar sideways the
 * moment its content passes the fold, and a list's rows change width. So the
 * scrollers below keep the bar's room at all times (`scrollbar-gutter`), and
 * what sits beside them gives the same room back through `--bar-room`.
 */
const css = [
  "./quiet.css",
  "./viewParts.css",
  "./conversation.css",
  "./panels.css",
  "./pages.css",
  "./projectDialogs.css",
  "./importPanel.css",
  "./usage.css",
  "../features/issues/issues.css",
  "../features/forge/discussion/discussion.css",
]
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
  it.each([".q-stream", ".q-page", ".q-draft-stage", ".q-scroll-mid"])(
    "%s keeps the bar's room on both sides of its centred column",
    (selector) => {
      expect(rule(selector)).toMatch(/scrollbar-gutter:\s*stable both-edges/);
    },
  );

  // Lists and panels whose content changes while they are looked at.
  it.each([
    ".q-side-list",
    ".q-git-changes",
    ".q-scroll",
    ".q-ph-body",
    ".q-term-list",
    ".q-diff-files",
    ".q-pr-picks",
    ".q-comp-menu-list",
    ".q-tg-pick",
    ".q-imp-list",
    ".q-fb-list",
    ".q-merge-list",
    ".q-issues-list",
    ".q-issues-detail",
    ".q-dsc-choices",
  ])("%s keeps the bar's room", (selector) => {
    expect(rule(selector)).toMatch(/scrollbar-gutter:\s*stable;/);
  });

  it("keeps no room in a popover whose list scrolls instead", () => {
    const root = new URL("../", import.meta.url);
    const popovers = readdirSync(root, { recursive: true, encoding: "utf8" })
      .filter((file) => file.endsWith(".tsx") && !file.endsWith(".test.tsx"))
      .flatMap((file) =>
        [
          ...readFileSync(new URL(file.replace(/\\/g, "/"), root), "utf8").matchAll(
            /<PopoverContent\b[\s\S]*?\n\s*>/g,
          ),
        ].map(([tag]) => ({ file, tag })),
      )
      .filter(({ tag }) => tag.includes("overflow-hidden"));
    expect(popovers.length).toBeGreaterThan(2);
    // The ones that scroll as a whole keep it themselves.
    expect(readFileSync(new URL("components/ui/popover.tsx", root), "utf8")).toContain(
      "[scrollbar-gutter:stable]",
    );
    const double = popovers.filter(({ tag }) => !tag.includes("[scrollbar-gutter:auto]"));
    expect(double.map(({ file }) => file)).toEqual([]);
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
