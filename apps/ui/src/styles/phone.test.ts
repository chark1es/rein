import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { phoneCss, quietCss } from "@/test/sheets";

/**
 * The phone's control scale (DESIGN.md "Phone"): one 34 px content button,
 * a 44 px main action, and 16 px / 44 px fields so iOS never zooms the page
 * on focus. phone.css holds the phone pass, and the sheets of the screens that
 * load later hold theirs at the end; neither may ever reach a desktop.
 */
const quiet = quietCss();
const phone = phoneCss();
const button = readFileSync(new URL("../components/ui/button.tsx", import.meta.url), "utf8");
const html = readFileSync(new URL("../../index.html", import.meta.url), "utf8");

/** The declarations of the first rule for `selector` after `from` in `css`. */
function rule(css: string, selector: string, from = 0): string {
  const start = css.indexOf(`${selector} {`, from);
  expect(start, `${selector} is missing`).toBeGreaterThan(-1);
  return css.slice(start, css.indexOf("}", start));
}

/** Drops comments, so a brace or "@media" in prose does not count. */
function code(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

describe("the phone control scale", () => {
  it("makes every content .q-btn 34 px with 14 px text on a phone", () => {
    const media = quiet.indexOf("@media (max-width: 639px) {\n  .q-btn:where(");
    expect(media).toBeGreaterThan(-1);
    const declarations = rule(quiet, ".q-btn:where(:not(.q-inline-start, .q-inline-end))", media);
    expect(declarations).toMatch(/height: 34px/);
    expect(declarations).toMatch(/font-size: 14px/);
    expect(declarations).toMatch(/border-radius: 8px/);
    // Right after the base rules, so later compact controls still win.
    expect(media).toBeLessThan(quiet.indexOf(".q-offline-action {"));
  });

  it("keeps .lg the 44 px main action on a phone", () => {
    expect(rule(quiet, ".q-ph .q-btn.lg")).toMatch(/height: 44px/);
  });

  it("gives <Button> the same tiers on a phone", () => {
    expect(button).toMatch(/sm: "[^"]*phone:h-8\.5 phone:rounded-lg phone:px-3 phone:text-base"/);
    expect(button).toMatch(
      /default: "[^"]*phone:h-8\.5 phone:rounded-lg phone:px-3 phone:text-base"/,
    );
    expect(button).toMatch(/lg: "[^"]*phone:h-11/);
  });

  it("makes fields 16 px text and 44 px tall on a phone", () => {
    const fields = code(phone);
    expect(rule(fields, ".q-fb-bar .q-input,\n  .q-ac-input.q-mono")).toMatch(/font-size: 16px/);
    // Issues loads its own sheet, so its fields say the same there.
    const issues = code(
      readFileSync(new URL("../features/issues/issues.css", import.meta.url), "utf8"),
    );
    expect(
      rule(issues, ".q-issue-notes,\n  .q-issue-title-input", issues.indexOf("max-width: 639px")),
    ).toMatch(/font-size: 16px/);
    expect(fields).toMatch(/\.q-input,\n\s+\.q-input\.q-mono,/);
    expect(rule(fields, 'input.q-input:not([type="checkbox"], [type="radio"])')).toMatch(
      /height: 44px/,
    );
  });

  it("keeps pinch zoom: the viewport does not cap the scale", () => {
    expect(html).not.toMatch(/maximum-scale|user-scalable/);
  });
});

describe("thread groups on a phone (ADR-145)", () => {
  it("spaces a section with groups once, not once per run or group", () => {
    const css = code(phone);
    // The phone list's own 16 px end padding is for the end of a list only.
    expect(rule(quiet, ".q-rows", quiet.indexOf("@media (max-width: 639px) {\n  .q-side"))).toMatch(
      /padding: 0 0 16px/,
    );
    expect(rule(css, ".q-tg-sec > .q-rows,\n  .q-tg-sec .q-tg-rows")).toMatch(/padding-bottom: 0/);
    expect(rule(css, ".q-tg-sec")).toMatch(/padding-bottom: 16px/);
    // One hairline between blocks instead of the desktop's stacked margins.
    const between = rule(css, ".q-tg-sec > * + .q-tg,\n  .q-tg-sec > * + .q-rows");
    expect(between).toMatch(/margin-top: 0/);
    expect(between).toMatch(/border-top: 1px solid var\(--line\)/);
  });
});

describe("phone.css", () => {
  it("puts every rule inside the phone media query", () => {
    const css = code(phone);
    let depth = 0;
    let inPhone = false;
    for (let index = 0; index < css.length; index += 1) {
      const char = css[index];
      if (char === "{") {
        if (depth === 0) {
          const prelude = css.slice(css.lastIndexOf("}", index) + 1, index).trim();
          expect(prelude, "a top-level rule outside the phone query").toBe(
            "@media (max-width: 639px)",
          );
          inPhone = true;
        }
        depth += 1;
      } else if (char === "}") {
        depth -= 1;
        if (depth === 0) inPhone = false;
      }
    }
    expect(depth).toBe(0);
    expect(inPhone).toBe(false);
  });

  it("is imported after the other stylesheets", () => {
    const globals = readFileSync(new URL("./globals.css", import.meta.url), "utf8");
    const imports = [...globals.matchAll(/@import "\.\/([a-z]+)\.css";/g)].map((match) => match[1]);
    expect(imports.at(-1)).toBe("phone");
  });

  it("leaves the lazily loaded memory screens to memory.css", () => {
    // memory.css loads with the memory screens, after phone.css, so a tie
    // would go to memory.css: their phone rules live there instead.
    const globals = readFileSync(new URL("./globals.css", import.meta.url), "utf8");
    expect(code(globals)).not.toMatch(/@import "\.\/memory\.css"/);
    expect(code(phone)).not.toMatch(/\.q-mem-/);
  });
});

describe("the phone draft", () => {
  it("caps the box's growth so Start stays on a short screen", () => {
    const css = code(phone);
    const at = css.indexOf("\n  .q-draft-comp textarea {");
    expect(at).toBeGreaterThan(-1);
    expect(css.slice(at, css.indexOf("}", at))).toContain(
      "max-height: min(208px, calc((100dvh - var(--rein-keyboard, 0px)) * 0.28))",
    );
  });

  it("puts everything over the box in one scroll area; the box and its controls row never shrink", () => {
    const css = code(phone);
    expect(rule(css, ".q-draft-ph-dock")).toMatch(/flex: 0 1 auto/);
    const above = rule(css, ".q-draft-ph-above");
    expect(above).toMatch(/overflow-y: auto/);
    // It takes what is left, but never less than 48 px while it holds anything.
    expect(above).toMatch(/flex: 0 1 auto/);
    expect(above).toMatch(/min-height: 48px/);
    expect(rule(css, ".q-draft-ph-above:empty")).toMatch(/display: none/);
    // Its parts stay whole and scroll, never squashed to nothing.
    expect(rule(css, ".q-draft-ph-above > *")).toMatch(/flex-shrink: 0/);
    expect(rule(css, ".q-draft-ph-dock > .q-draft-comp")).toMatch(/flex: none/);
    // No part of the box gives way any more.
    expect(css).not.toMatch(/\.q-draft-comp > \.q-att-tray/);
    expect(css).not.toMatch(/\.q-draft-ph-dock > \.q-draft-notes/);
  });

  it("gives the heading the room the dock leaves, without the heading sizing it", () => {
    const css = code(phone);
    expect(rule(css, ".q-draft-ph-room")).toMatch(/flex: 1 1 0/);
    expect(rule(css, ".q-draft-ph-hero")).toMatch(/position: absolute/);
    expect(rule(css, ".q-draft-ph-hero.measuring")).toMatch(/visibility: hidden/);
  });

  it("keeps the heading to the screen's width and ellipsizes a long project inside its sentence", () => {
    const css = code(phone);
    const body = rule(css, ".q-ph-hero-body");
    expect(body).toMatch(/width: 100%/);
    expect(body).toMatch(/min-width: 0/);
    expect(rule(css, ".q-ph-hero-line")).toMatch(/min-width: 0/);
    expect(rule(css, ".q-ph-hero-line > *")).toMatch(/flex-shrink: 0/);
    const picker = rule(css, ".q-ph-hero-line > .q-hero-picker");
    expect(picker).toMatch(/flex: 0 1 auto/);
    expect(picker).toMatch(/min-width: 0/);
  });

  it("fades the sideways-scrolling controls row only while more of it is hidden", () => {
    expect(rule(code(phone), ".q-draft-comp .q-tctrls[data-overflow]:not([data-at-end])")).toMatch(
      /mask-image: linear-gradient\(to right, #000 calc\(100% - 28px\), transparent\)/,
    );
  });

  it("wraps a subagent row's actions in the phone sheet instead of running past the row", () => {
    // Checked in a browser at 360 px in English and Spanish (FIX-R2 item 9):
    // three buttons on one line overflowed a nested row's clipped group.
    const css = code(phone);
    const group = rule(css, ".q-ph-sa-acts");
    expect(group).toMatch(/flex-wrap: wrap/);
    expect(rule(css, ".q-ph-sa-acts > .q-btn")).toMatch(/flex: 1 1 auto/);
    const sheet = readFileSync(
      new URL("../components/panel/PhonePanelSheet.tsx", import.meta.url),
      "utf8",
    );
    expect(sheet).not.toMatch(/display: "flex", gap: 10, marginTop: 10/);
    expect(sheet.match(/className="q-ph-sa-acts"/g)?.length).toBe(2);
  });

  it("puts a delegated line's meta under its title so the title is not cut", () => {
    // FIX-R2 item 11: "Delegated F…" because status, model and time took the row.
    const css = code(phone);
    expect(rule(css, ".q-sub-row")).toMatch(/display: grid/);
    expect(rule(css, ".q-sub-row")).toMatch(/height: auto/);
    const meta = rule(css, ".q-sub-row > .q-sub-row-meta");
    expect(meta).toMatch(/grid-row: 2/);
    expect(meta).toMatch(/text-overflow: ellipsis/);
    expect(rule(css, ".q-sub-row > .t")).toMatch(/grid-row: 1/);
  });
});

describe("the phone thread composer (ADR-165)", () => {
  /** Every rule whose selector names a phone composer part. */
  function composerRules(): { selector: string; body: string }[] {
    return Array.from(code(phone).matchAll(/([^{}]+)\{([^{}]*)\}/g))
      .map((match) => ({ selector: (match[1] ?? "").trim(), body: match[2] ?? "" }))
      .filter((found) => /\.q-ph-(pill|row|text|tools|plus|enhance|send)/.test(found.selector));
  }

  /** A declaration's pixel value in a rule's body (0 when it has none). */
  function px(body: string, property: string): number {
    const found = body.match(new RegExp(`(?:^|[\\s;])${property}\\s*:\\s*(-?[\\d.]+)px`));
    return found ? Number(found[1]) : 0;
  }

  it("leaves the text at least 40% of the one row at 320 px", () => {
    const css = code(phone);
    // The pill sits 12 px from the screen's edges (16 px of dock, -4 px of
    // margin) inside a 1 px hairline.
    expect(px(rule(css, ".q-ph-pill"), "margin-inline")).toBe(-4);
    const row = 320 - 2 * 12 - 2;
    const target = px(rule(css, ".q-ph-row .q-ibtn"), "width");
    const model = px(rule(css, ".q-ph-pill:not([data-expanded]) .q-ph-tools .q-model"), "width");
    const send = px(rule(css, ".q-ph-tools .q-send,\n  .q-ph-tools .q-send.ready"), "width");
    const padding = px(rule(css, ".q-ph-row"), "padding-inline") * 2;
    // Attach and the microphone are icon buttons; the model and Send are fixed.
    expect(model).toBeGreaterThan(0);
    const text = row - padding - 2 * target - model - send;
    expect(text / row).toBeGreaterThanOrEqual(0.4);
  });

  it("mirrors in right-to-left text: no physical left or right", () => {
    const rules = composerRules();
    expect(rules.length).toBeGreaterThan(10);
    for (const { selector, body } of rules) {
      expect(body, selector).not.toMatch(
        /(^|[\s;])(left|right|(padding|margin|border)-(left|right)[\w-]*)\s*:/,
      );
      // Four values with different sides set left and right apart.
      for (const shorthand of body.matchAll(/(?:^|[\s;])(padding|margin)\s*:\s*([^;]+);/g)) {
        const sides = (shorthand[2] ?? "").trim().split(/\s+/);
        if (sides.length === 4) expect(sides[1], `${selector} ${shorthand[1]}`).toBe(sides[3]);
      }
    }
  });
});

describe("the on-screen keyboard", () => {
  const globals = readFileSync(new URL("./globals.css", import.meta.url), "utf8");

  it("ends the app above it and gives the tab bar's room to the page", () => {
    expect(rule(globals, "#root")).toMatch(/height: calc\(100dvh - var\(--rein-keyboard, 0px\)\)/);
    expect(rule(quiet, ':root[data-keyboard="open"] .q-ph-tabbar')).toMatch(/display: none/);
  });

  it("keeps no room for a home indicator the keyboard covers", () => {
    expect(rule(quiet, ':root[data-keyboard="open"]')).toMatch(/--safe-bottom: 0px/);
    expect(rule(code(phone), ".q-draft-ph-dock")).toMatch(/max\(12px, var\(--safe-bottom\)\)/);
  });
});

describe("the inbox's New thread button", () => {
  it("fits the Settled heading and button gap in one screen when the list is short", () => {
    const css = code(phone);
    const body = rule(css, ".q-ph-fab-room > .q-ph-body");
    expect(body).toMatch(/display: flex/);
    expect(body).toMatch(/flex-direction: column/);
    const list = rule(css, ".q-ph-fab-room > .q-ph-body > :is(.q-inbox, .q-home-empty)");
    expect(list).toMatch(/min-height: 0/);
    expect(list).toMatch(/flex: 1 0 auto/);
    expect(rule(css, ".q-ph-fab-gap")).toMatch(/flex: none/);
  });

  it("is a 56 px target the last row scrolls clear of", () => {
    const css = code(phone);
    const fab = rule(css, ".q-ph-fab");
    expect(fab).toMatch(/width: 56px/);
    expect(fab).toMatch(/height: 56px/);
    expect(fab).toMatch(/bottom: 16px/);
    // The button and 16 px on either side of it.
    expect(rule(css, ".q-ph-fab-gap")).toMatch(/height: 88px/);
  });
});
