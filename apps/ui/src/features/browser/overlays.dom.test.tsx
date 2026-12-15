// @vitest-environment jsdom

import { describe, expect, it } from "vitest";
import { watchOverlays } from "./BrowserPane";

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
