// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";

import {
  hasPreviewOrigin,
  preparePreviewFrame,
  previewCapabilities,
  releasePreviewFrame,
} from "./previewFrame";

type Internals = { invoke: unknown };

function installShell(
  invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown>,
) {
  (window as unknown as { __TAURI_INTERNALS__?: Internals }).__TAURI_INTERNALS__ = { invoke };
}

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: Internals }).__TAURI_INTERNALS__;
});

describe("preview origin", () => {
  it("stores the document through the shell and returns only its URL", async () => {
    const calls: { command: string; args?: Record<string, unknown> | undefined }[] = [];
    installShell(async (command, args) => {
      calls.push({ command, args });
      if (command === "preview_prepare") {
        return { url: "rein-preview://localhost/abc123" };
      }
      return null;
    });

    expect(hasPreviewOrigin()).toBe(true);
    const prepared = await preparePreviewFrame("<p>hi</p>");
    // The bridge token is already in the document; the shell does not mint a
    // second one for the frame.
    expect(prepared).toEqual({ url: "rein-preview://localhost/abc123" });
    expect(calls[0]).toEqual({ command: "preview_prepare", args: { html: "<p>hi</p>" } });
    // An MCP App asks for its own header policy (ADR-149).
    await preparePreviewFrame("<p>app</p>", "mcp-app");
    expect(calls.at(-1)).toEqual({
      command: "preview_prepare",
      args: { html: "<p>app</p>", kind: "mcp-app" },
    });
    calls.splice(1);

    await releasePreviewFrame(prepared?.url ?? null);
    expect(calls[1]).toEqual({
      command: "preview_release",
      args: { url: "rein-preview://localhost/abc123" },
    });
  });

  it("asks the shell what its WebView can do", async () => {
    installShell(async (command) => {
      if (command === "preview_capabilities") {
        return { platform: "android", documentStartScripts: false };
      }
      return null;
    });
    expect(await previewCapabilities()).toEqual({
      platform: "android",
      documentStartScripts: false,
    });
  });

  it("reports a failed or unreadable capability answer as unknown", async () => {
    // A null version is the shell's way of saying it could not tell; an
    // unparseable platform or a missing field is no better. None of them may
    // be read as "supported".
    installShell(async () => ({ platform: "android", documentStartScripts: null }));
    expect(await previewCapabilities()).toEqual({
      platform: "android",
      documentStartScripts: "unknown",
    });

    installShell(async () => ({ platform: "wherever" }));
    expect(await previewCapabilities()).toEqual({
      platform: "unknown",
      documentStartScripts: "unknown",
    });

    installShell(async () => {
      throw new Error("no such command");
    });
    expect(await previewCapabilities()).toEqual({
      platform: "unknown",
      documentStartScripts: "unknown",
    });
  });

  it("keeps srcdoc in the browser build", async () => {
    expect(hasPreviewOrigin()).toBe(false);
    expect(await preparePreviewFrame("<p>hi</p>")).toBeNull();
    expect(await previewCapabilities()).toBeNull();
    // Releasing without a shell is a no-op, never a throw.
    await releasePreviewFrame("rein-preview://localhost/abc123");
  });

  it("falls back when the shell refuses the document", async () => {
    installShell(async () => {
      throw new Error("too large");
    });
    expect(await preparePreviewFrame("<p>hi</p>")).toBeNull();
  });
});
