import { describe, expect, it } from "bun:test";
import { readFile } from "node:fs/promises";
import {
  APP_BASE,
  hostedIndex,
  ICONS,
  MCP_APP_LOADER_FILE,
  manifest,
  PREVIEW_LOADER_FILE,
  previewLoader,
} from "./hosted";

const root = new URL("../../../", import.meta.url);

describe("hosted web app manifest", () => {
  it("installs at /app/ and stays inside it", () => {
    const app = manifest();
    expect(app.start_url).toBe(APP_BASE);
    expect(app.scope).toBe(APP_BASE);
    expect(app.id).toBe(APP_BASE);
    expect(app.display).toBe("standalone");
    for (const icon of app.icons as Array<{ src: string }>) {
      expect(icon.src.startsWith(APP_BASE)).toBe(true);
    }
  });

  it("ships the brand icons unchanged", async () => {
    const pairs: Array<[string, string]> = [
      ["apps/web/static/icon-256.png", "apps/desktop/src-tauri/icons/128x128@2x.png"],
      ["apps/web/static/icon-512.png", "apps/desktop/src-tauri/icons/icon.png"],
      ["apps/web/static/icon.svg", "design/brand/app-icon.svg"],
    ];
    for (const [copy, source] of pairs) {
      const [a, b] = await Promise.all([
        readFile(new URL(copy, root)),
        readFile(new URL(source, root)),
      ]);
      expect(Buffer.compare(a, b)).toBe(0);
    }
    expect(ICONS.map((icon) => icon.src)).toEqual([
      "icons/icon-256.png",
      "icons/icon-512.png",
      "icons/icon.svg",
    ]);
  });
});

describe("hosted index.html", () => {
  const built = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="theme-color" content="#0d1017" />
    <link rel="icon" type="image/svg+xml" href="/app/favicon.svg" />
    <title>rein</title>
  </head>
  <body><div id="root"></div></body>
</html>`;

  it("links the manifest and swaps the single theme color for a light/dark pair", () => {
    const html = hostedIndex(built);
    expect(html).toContain('<link rel="manifest" href="/app/manifest.webmanifest" />');
    expect(html).toContain('<link rel="apple-touch-icon" href="/app/icons/icon-256.png" />');
    expect(html).not.toContain("#0d1017");
    expect(html.match(/name="theme-color"/g)).toHaveLength(2);
    expect(html).toContain('<meta name="referrer" content="no-referrer" />');
    expect(html.indexOf("manifest")).toBeLessThan(html.indexOf("</head>"));
  });

  it("refuses a page without a head", () => {
    expect(() => hostedIndex("<html></html>")).toThrow();
  });
});

describe("preview loader", () => {
  it("sits where the app and the relay expect it", async () => {
    const ui = await readFile(new URL("apps/ui/src/features/preview/previewFrame.ts", root), "utf8");
    expect(ui).toContain(`PREVIEW_LOADER_PATH = "/${PREVIEW_LOADER_FILE}"`);
    const relay = await readFile(new URL("crates/rein-connect/src/web.rs", root), "utf8");
    expect(relay).toContain(`APP_PREVIEW_LOADER: &str = "/app/${PREVIEW_LOADER_FILE}"`);
  });

  it("has an MCP App twin where the app and the relay expect it", async () => {
    const ui = await readFile(new URL("apps/ui/src/features/preview/previewFrame.ts", root), "utf8");
    expect(ui).toContain(`MCP_APP_LOADER_PATH = "/${MCP_APP_LOADER_FILE}"`);
    const relay = await readFile(new URL("crates/rein-connect/src/web.rs", root), "utf8");
    expect(relay).toContain(`APP_MCP_APP_LOADER: &str = "/app/${MCP_APP_LOADER_FILE}"`);
    expect(MCP_APP_LOADER_FILE).not.toBe(PREVIEW_LOADER_FILE);
  });

  it("asks its parent for the document and writes only that", () => {
    const html = previewLoader();
    expect(html).toContain('parent.postMessage({ type: "rein:preview-loader" }, "*")');
    expect(html).toContain("event.source !== parent");
    expect(html).toContain('data.type !== "rein:preview-document"');
    // No network, no storage: the page is the prepared document alone.
    expect(html).not.toMatch(/fetch|localStorage|indexedDB|src=/);
  });
});
