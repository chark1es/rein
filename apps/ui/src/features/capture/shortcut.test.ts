import { afterEach, describe, expect, it } from "vitest";

import {
  applyRebind,
  bindingFor,
  defaultTakenBy,
  resetAllBindings,
  resetBinding,
  setGlobalShortcut,
} from "@/lib/keybindings";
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

describe("the capture chord in rein's own shortcuts", () => {
  afterEach(() => {
    resetAllBindings();
    setGlobalShortcut(null);
  });

  it("refuses to rebind a command onto the capture chord while capture is on", () => {
    setGlobalShortcut("mod+shift+alt+c");
    expect(applyRebind("theme.toggle", "mod+shift+alt+c")).toEqual({
      ok: false,
      code: "windowCapture",
    });
    setGlobalShortcut(null);
    expect(applyRebind("theme.toggle", "mod+shift+alt+c")).toEqual({ ok: true });
  });

  it("never resets a command onto the capture chord", () => {
    // The model picker moves off Cmd/Ctrl+Alt+M; capture takes that chord.
    expect(applyRebind("composer.modelPicker", "mod+alt+j")).toEqual({ ok: true });
    expect(checkCaptureShortcut("mod+alt+m", false)).toEqual({ ok: true });
    setGlobalShortcut("mod+alt+m");
    // Reset: the picker does not land on the chord the OS now takes first.
    resetBinding("composer.modelPicker");
    expect(bindingFor("composer.modelPicker")).not.toBe("mod+alt+m");
    expect(defaultTakenBy("composer.modelPicker")).toEqual({
      binding: "mod+alt+m",
      by: "windowCapture",
    });
    // Capture off: the default comes back.
    setGlobalShortcut(null);
    expect(bindingFor("composer.modelPicker")).toBe("mod+alt+m");
  });
});
