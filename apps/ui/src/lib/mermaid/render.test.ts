import { describe, expect, it } from "vitest";

import { DIAGRAM_MAX_CHARS } from "./drawings";
import { loadDiagram, renderDiagram } from "./render";

const FLOW = "flowchart LR\n  A[Start] --> B[End]";

describe("renderDiagram", () => {
  it("draws a diagram with its size, in plain colours old webviews know", async () => {
    await loadDiagram(FLOW);
    const drawing = await renderDiagram(FLOW, "light");
    expect(drawing?.svg).toMatch(/^<svg /);
    expect(drawing?.width).toBeGreaterThan(0);
    expect(drawing?.height).toBeGreaterThan(0);
    expect(drawing?.svg).not.toMatch(/var\(|\(from /);
  });

  it("draws light and dark differently", async () => {
    const light = await renderDiagram(FLOW, "light");
    const dark = await renderDiagram(FLOW, "dark");
    expect(dark?.svg).not.toBe(light?.svg);
  });

  it("answers null for a syntax error, an unknown kind and a source over the limit", async () => {
    expect(await renderDiagram("flowchart LR\n  A --> [", "light")).toBeNull();
    expect(await renderDiagram("just some words", "light")).toBeNull();
    expect(await renderDiagram(`${FLOW}\n%% ${"x".repeat(DIAGRAM_MAX_CHARS)}`, "light")).toBeNull();
  });

  it("writes markup in a label as text, whatever the diagram's own settings ask for", async () => {
    const drawing = await renderDiagram(
      '%%{init: {"securityLevel": "loose", "imageLabels": true, "htmlLabels": true}}%%\n' +
        "flowchart LR\n" +
        "  A[\"<script>alert(1)</script><img src='https://e.example/x.png' onerror='alert(1)'>\"] --> B\n" +
        '  click B "javascript:alert(1)"',
      "light",
    );
    expect(drawing).not.toBeNull();
    expect(drawing?.svg).not.toMatch(/<script|<img|<image|<foreignObject|javascript:/i);
    expect(drawing?.svg).toContain("&lt;script&gt;");
  });
});
