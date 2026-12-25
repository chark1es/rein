import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { describe, expect, it } from "vitest";

const MANIFEST = readFileSync(
  resolve(__dirname, "../../../../mobile/native/android/app/src/main/AndroidManifest.xml"),
  "utf8",
);

function permissions(): string[] {
  return [...MANIFEST.matchAll(/<uses-permission\s+android:name="([^"]+)"/g)].map(
    (match) => match[1] ?? "",
  );
}

describe("the Android app's permissions", () => {
  it("declares both permissions wry asks for before it lets the webview record", () => {
    // wry's RustWebChromeClient requests RECORD_AUDIO and MODIFY_AUDIO_SETTINGS
    // together for an audio capture and denies it unless both are granted; an
    // undeclared permission is never granted, so dictation needs both here.
    expect(permissions()).toEqual(
      expect.arrayContaining([
        "android.permission.RECORD_AUDIO",
        "android.permission.MODIFY_AUDIO_SETTINGS",
      ]),
    );
  });

  it("asks for nothing a feature does not use", () => {
    expect([...permissions()].sort()).toEqual(
      [
        // Network changes and lifted background blocks (ADR-221).
        "android.permission.ACCESS_NETWORK_STATE",
        "android.permission.INTERNET",
        "android.permission.MODIFY_AUDIO_SETTINGS",
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.POST_PROMOTED_NOTIFICATIONS",
        "android.permission.RECORD_AUDIO",
      ].sort(),
    );
  });
});
