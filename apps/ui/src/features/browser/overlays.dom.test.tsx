// @vitest-environment jsdom

import { describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { watchOverlays } from "./BrowserPane";
import { noticeOverPage } from "./noticeCover";

await ensureNamespaces(["thread"]);

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("watching rein's overlays over the page", () => {
  it("hears portals and overlay state, not the thread's streaming text", async () => {
    const root = document.createElement("div");
    root.id = "root";
    const stream = document.createElement("p");
    root.appendChild(stream);
    document.body.appendChild(root);
    let changes = 0;
    const stop = watchOverlays(document.body, () => {
      changes += 1;
    });
    // Tokens streaming into the thread.
    for (let i = 0; i < 20; i += 1) stream.appendChild(document.createTextNode(`token ${i} `));
    stream.appendChild(document.createElement("span"));
    await flush();
    expect(changes).toBe(0);
    // A menu's portal opens, then changes state.
    const portal = document.createElement("div");
    document.body.appendChild(portal);
    await flush();
    expect(changes).toBe(1);
    const menu = document.createElement("div");
    portal.appendChild(menu);
    menu.setAttribute("role", "menu");
    await flush();
    expect(changes).toBe(2);
    stop();
    root.remove();
    portal.remove();
  });
});

describe("a notice card over the page", () => {
  const rect = (left: number, top: number, width: number, height: number) =>
    ({ left, top, right: left + width, bottom: top + height, width, height }) as DOMRect;

  it("covers the page only where a card meets the page box", () => {
    const float = document.createElement("div");
    float.className = "q-notice-float";
    const card = document.createElement("section");
    float.appendChild(card);
    document.body.appendChild(float);
    float.getBoundingClientRect = () => rect(0, 0, 2000, 2000);
    const page = { x: 0, y: 136, width: 1000, height: 664 };
    card.getBoundingClientRect = () => rect(500, 112, 480, 100);
    expect(noticeOverPage(page)).toBe(true);
    card.getBoundingClientRect = () => rect(500, 20, 480, 100);
    expect(noticeOverPage(page)).toBe(false);
    // Beside a phone-size page centred in a wide panel.
    card.getBoundingClientRect = () => rect(1100, 150, 480, 100);
    expect(noticeOverPage({ x: 605, y: 136, width: 390, height: 664 })).toBe(false);
    // A card scrolled out of its float's view covers nothing.
    float.getBoundingClientRect = () => rect(500, 60, 496, 200);
    card.getBoundingClientRect = () => rect(500, 300, 480, 100);
    expect(noticeOverPage(page)).toBe(false);
    float.getBoundingClientRect = () => rect(0, 0, 2000, 2000);
    // A card that is not drawn (its float hidden under a sheet) covers nothing.
    card.getBoundingClientRect = () => rect(0, 0, 0, 0);
    expect(noticeOverPage(page)).toBe(false);
    float.remove();
    expect(noticeOverPage(page)).toBe(false);
  });
});
