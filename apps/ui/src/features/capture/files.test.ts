import { describe, expect, it } from "vitest";

import type { CaptureResult } from "@/lib/platform/windowCapture";

import { appTextBody, captureFiles, captureStem, MAX_STEM_CHARS } from "./files";

const NOW = new Date(2026, 11, 14, 9, 5, 7);
/** Built at runtime so the source holds no invisible character. */
const RTL_OVERRIDE = String.fromCharCode(0x202e);

function result(patch: Partial<CaptureResult> = {}): CaptureResult {
  return {
    id: 1,
    app_name: "Terminal",
    window_title: "npm run dev — ~/site",
    app_text: { state: "off" },
    image_bytes: 4,
    ...patch,
  };
}

describe("captureStem", () => {
  it("names the app and window, safe for every file system", () => {
    expect(captureStem(result(), NOW)).toBe("Terminal – npm run dev — ~ site");
    expect(
      captureStem(result({ app_name: `A${RTL_OVERRIDE}pp`, window_title: 'x<y>:"z"?\u0000' }), NOW),
    ).toBe("A pp – x y z");
  });

  it("keeps a title that already names the app once", () => {
    expect(captureStem(result({ app_name: "Mail", window_title: "Inbox – Mail" }), NOW)).toBe(
      "Inbox – Mail",
    );
    expect(captureStem(result({ window_title: null }), NOW)).toBe("Terminal");
  });

  it("falls back to a timestamp when nothing names the window", () => {
    expect(captureStem(result({ app_name: null, window_title: " ... " }), NOW)).toBe(
      "window-20261214-090507",
    );
  });

  it("cuts long names on a character boundary", () => {
    const stem = captureStem(result({ app_name: "日".repeat(300), window_title: null }), NOW);
    expect(Array.from(stem)).toHaveLength(MAX_STEM_CHARS);
  });
});

describe("captureFiles", () => {
  it("makes only the picture when there is no app text", () => {
    const files = captureFiles(result(), new ArrayBuffer(4), NOW);
    expect(files.image.name).toBe("Terminal – npm run dev — ~ site.png");
    expect(files.image.type).toBe("image/png");
    expect(files.image.size).toBe(4);
    expect(files.text).toBeNull();
    const unavailable = captureFiles(
      result({ app_text: { state: "unavailable" } }),
      new ArrayBuffer(4),
      NOW,
    );
    expect(unavailable.text).toBeNull();
  });

  it("puts the app text beside the picture, naming the app and window", async () => {
    const files = captureFiles(
      result({
        app_text: { state: "included", text: "Error: boom", truncated: true, timed_out: false },
      }),
      new ArrayBuffer(4),
      NOW,
    );
    expect(files.text?.name).toBe("Terminal – npm run dev — ~ site.txt");
    expect(files.text?.type).toBe("text/plain");
    const body = await files.text?.text();
    expect(body).toContain("App: Terminal\nWindow: npm run dev — ~/site\n");
    expect(body).toContain("Cut short: the window had more text");
    expect(body?.endsWith("\n\nError: boom\n")).toBe(true);
  });

  it("leaves out lines it has nothing for", () => {
    const body = appTextBody(
      { app_name: null, window_title: null },
      { state: "included", text: "hi", truncated: false, timed_out: true },
    );
    expect(body).not.toContain("App:");
    expect(body).not.toContain("Window:");
    expect(body).toContain("too slow");
  });
});
