// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS } from "@/features/attachments/chunker";

import { SHARE_RECEIVED_EVENT, type Share, shareInboxBridge } from "./shareInbox";

const ANDROID = resolve(__dirname, "../../../../mobile/native/android/app/src/main");
const native = (path: string) => readFileSync(resolve(ANDROID, path), "utf8");

function shell(
  invoke: (command: string, args?: Record<string, unknown>) => unknown,
  agent: string,
) {
  vi.stubGlobal("navigator", { ...window.navigator, userAgent: agent });
  Object.assign(window, {
    __TAURI_INTERNALS__: {
      invoke: vi.fn(async (...call) => invoke(...(call as [string]))),
      transformCallback: vi.fn(),
    },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

describe("the share inbox bridge", () => {
  it("exists only in the Android app", () => {
    expect(shareInboxBridge()).toBeNull();
    shell(() => null, "iPhone");
    expect(shareInboxBridge()).toBeNull();
    shell(() => null, "Linux; Android 16");
    expect(shareInboxBridge()).not.toBeNull();
  });

  it("reads a file part by part, and refuses one that ends early", async () => {
    const parts: Record<number, string> = { 0: btoa("abc"), 3: btoa("\u00ff") };
    shell((_command, args) => ({ data: parts[Number(args?.offset)] ?? "" }), "Android");
    const file = { key: 2, name: "a.png", mime: "image/png", size: 4 };
    const share: Share = { id: "s1", text: null, files: [file], leftOut: 0 };
    const bridge = shareInboxBridge();
    const read = await bridge?.read(share, file);
    expect([read?.name, read?.type, read?.size]).toEqual(["a.png", "image/png", 4]);
    await expect(bridge?.read(share, { ...file, size: 5 })).rejects.toThrow();
  });
});

describe("what Android offers rein", () => {
  it("lists the types the shell accepts, and no other", () => {
    const manifest = native("AndroidManifest.xml");
    const filter = manifest.match(
      /<intent-filter>(?:(?!<\/intent-filter>)[\s\S])*action\.SEND"[\s\S]*?<\/intent-filter>/,
    )?.[0];
    expect(filter).toContain("android.intent.action.SEND_MULTIPLE");
    const offered = [...(filter ?? "").matchAll(/mimeType="([^"]+)"/g)].map((match) => match[1]);
    const rules = native("java/dev/spwnd/rein/ShareInbox.kt");
    const accepted = [...rules.matchAll(/^ {6}"(application\/[^"]+)"/gm)].map((match) => match[1]);
    expect(accepted.length).toBeGreaterThan(5);
    expect([...offered].sort()).toEqual(
      ["text/*", "image/*", "application/octet-stream", ...accepted].sort(),
    );
  });

  it("agrees with the page on the limits and the event", () => {
    const rules = native("java/dev/spwnd/rein/ShareInbox.kt");
    expect(rules).toContain(`MAX_FILES = ${MAX_ATTACHMENTS}\n`);
    expect(rules).toContain(
      `MAX_FILE_BYTES = ${MAX_ATTACHMENT_BYTES / 1024 / 1024}L * 1024 * 1024`,
    );
    expect(native("java/dev/spwnd/rein/MainActivity.kt")).toContain(`'${SHARE_RECEIVED_EVENT}'`);
  });
});
