import { describe, expect, it } from "vitest";

import { bindingFor } from "@/lib/keybindings";
import { DEFAULT_CAPTURE_SHORTCUT } from "@/lib/platform/windowCapture";

import { checkCaptureShortcut } from "./shortcut";

describe("checkCaptureShortcut", () => {
  it("takes the default, which no rein command uses", () => {
    expect(checkCaptureShortcut(DEFAULT_CAPTURE_SHORTCUT, true)).toEqual({ ok: true });
    expect(checkCaptureShortcut("mod+alt+f5", false)).toEqual({ ok: true });
  });

  it("refuses chords an app or the system owns, like the shell does", () => {
    expect(checkCaptureShortcut("mod+k", false)).toEqual({
      ok: false,
      problem: "needs_second_modifier",
    });
    expect(checkCaptureShortcut("alt+shift+c", false)).toEqual({
      ok: false,
      problem: "malformed",
    });
    expect(checkCaptureShortcut("mod+shift+enter", false)).toEqual({
      ok: false,
      problem: "unsupported_key",
    });
    expect(checkCaptureShortcut("mod+shift+4", true)).toEqual({
      ok: false,
      problem: "system_screenshot",
    });
  });

  it("refuses a chord one of rein's commands uses", () => {
    // Cmd/Ctrl+Alt+M opens the model picker.
    expect(bindingFor("composer.modelPicker")).toBe("mod+alt+m");
    expect(checkCaptureShortcut("mod+alt+m", false)).toEqual({
      ok: false,
      problem: "in_app",
      command: "composer.modelPicker",
    });
  });
});
