// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

/**
 * A settings page caps its children at the form's column. Dialogs and their
 * scrims render in place, so they are children too: the cap once stretched a
 * dialog to the column and left the scrim over only part of the window.
 */
describe("the settings column", () => {
  const css = readFileSync(resolve(__dirname, "quiet.css"), "utf8").replace(
    /\/\*[\s\S]*?\*\//g,
    "",
  );
  const selectors = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, , body]) => /(?:^|[\s;])max-width:/.test(body ?? ""))
    .map(([, selector]) => (selector ?? "").trim())
    .filter((selector) => selector.startsWith(".q-form:not(.wide) >"));

  it("caps the page's blocks, never a dialog or its scrim", () => {
    // The desktop's cap and the phone's reset of it.
    expect(selectors).toHaveLength(2);
    document.body.innerHTML = `
      <div class="q-form">
        <section></section>
        <div popover="manual" role="presentation"></div>
        <div popover="manual" role="dialog"></div>
      </div>`;
    for (const selector of selectors) {
      const capped = [...document.querySelectorAll(selector)].map((node) => node.tagName);
      expect(capped, selector).toEqual(["SECTION"]);
    }
  });
});
