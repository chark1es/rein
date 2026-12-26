/**
 * Windows contrast themes replace backgrounds and drop shadows, which is all
 * that told a switch that is on from one that is off, or the selected thread
 * from its neighbours (ADR-261). This draws those controls with the real
 * stylesheet in a Chromium that emulates such a theme and compares what the
 * person would see. It needs a Chromium (see chromiumSweep.ts).
 */

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { type Browser, chromium, type Page } from "playwright-core";
import { afterAll, beforeAll, expect, it } from "vitest";

import { sweepChromium, sweepOrSkip, uiRoot } from "@/test/chromiumSweep";

const css = readFileSync(join(uiRoot, "src/styles/quiet.css"), "utf8");

const BODY = `
  <button id="off" role="switch" aria-checked="false"><span id="off-thumb">.</span></button>
  <button id="on" role="switch" aria-checked="true"><span id="on-thumb">.</span></button>
  <span id="unticked" class="q-check"></span>
  <span id="ticked" class="q-check on"></span>
  <div id="row" class="q-row">One</div>
  <div id="selected" class="q-row sel"><span id="selected-title" class="q-row-title">Two</span></div>
  <button id="answer" class="q-ask-opt" aria-pressed="false">A</button>
  <button id="chosen" class="q-ask-opt" aria-pressed="true">B</button>
  <button id="tab" role="tab" aria-selected="false">Changes</button>
  <button id="current" role="tab" aria-selected="true">Files</button>
  <label class="q-side-search" id="search"><input id="field" /></label>
`;

sweepOrSkip("Windows contrast themes", () => {
  let browser: Browser;
  let page: Page;

  beforeAll(async () => {
    browser = await chromium.launch(sweepChromium ? { executablePath: sweepChromium } : {});
    page = await browser.newPage({ forcedColors: "active" });
    await page.setContent(`<style>${css}</style>${BODY}`);
  }, 60_000);

  afterAll(async () => {
    await browser?.close();
  });

  const style = (id: string, property: string) =>
    page.evaluate(
      ([id, property]) =>
        getComputedStyle(document.getElementById(id as string) as Element).getPropertyValue(
          property as string,
        ),
      [id, property],
    );

  it.each([
    ["off", "on"],
    ["unticked", "ticked"],
    ["row", "selected"],
    ["answer", "chosen"],
    ["tab", "current"],
  ])("tells %s from %s", async (plain, chosen) => {
    expect(await style(chosen, "background-color")).not.toBe(
      await style(plain, "background-color"),
    );
    expect(await style(chosen, "color")).not.toBe(await style(chosen, "background-color"));
  });

  it("keeps a switch's edge and thumb visible, on or off", async () => {
    for (const id of ["off", "on"]) {
      expect(await style(id, "border-top-width")).toBe("1px");
      expect(await style(`${id}-thumb`, "background-color")).not.toBe(
        await style(id, "background-color"),
      );
    }
    expect(await style("unticked", "border-top-style")).toBe("solid");
  });

  it("keeps the words on a selected row readable", async () => {
    expect(await style("selected-title", "color")).toBe(await style("selected", "color"));
  });

  it("outlines a field that has the focus", async () => {
    expect(await style("search", "outline-style")).toBe("none");
    await page.focus("#field");
    expect(await style("search", "outline-style")).toBe("solid");
  });
});
