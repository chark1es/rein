import { afterEach, describe, expect, it } from "vitest";

import {
  applyRebind,
  bindingFor,
  defaultTakenBy,
  globalShortcut,
  resetAllBindings,
  resetBinding,
  setGlobalShortcut,
} from "@/lib/keybindings";
import {
  type CaptureStatus,
  DEFAULT_CAPTURE_SHORTCUT,
  type PortalBinding,
} from "@/lib/platform/windowCapture";

import { captureShortcutState, checkCaptureShortcut, reserveCaptureChord } from "./shortcut";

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

describe("what the Wayland desktop bound", () => {
  afterEach(() => {
    resetAllBindings();
    setGlobalShortcut(null);
  });

  const wayland = (
    portal: PortalBinding | null,
    error: CaptureStatus["shortcut_error"] = null,
  ): CaptureStatus => ({
    platform: "wayland",
    supported: true,
    settings: { enabled: true, include_app_text: false, shortcut: DEFAULT_CAPTURE_SHORTCUT },
    registrar: "portal",
    shortcut_error: error,
    portal,
    screen_recording: "not_needed",
    accessibility: "not_needed",
  });

  it("reserves the keys the desktop bound, not the ones rein asked for", () => {
    const status = wayland({
      state: "bound",
      trigger: "Ctrl+Alt+F7",
      chord: "mod+alt+f7",
      verified: true,
    });
    expect(captureShortcutState(status)).toEqual({
      kind: "live",
      chord: "mod+alt+f7",
      desktop: "Ctrl+Alt+F7",
    });
    reserveCaptureChord(status);
    expect(globalShortcut()).toBe("mod+alt+f7");
    expect(applyRebind("theme.toggle", DEFAULT_CAPTURE_SHORTCUT)).toEqual({ ok: true });
  });

  it("calls a reassignment onto the model picker's chord a clash and reserves nothing", () => {
    const status = wayland({
      state: "bound",
      trigger: "Ctrl+Alt+M",
      chord: "mod+alt+m",
      verified: true,
    });
    expect(captureShortcutState(status)).toEqual({
      kind: "clash",
      command: "composer.modelPicker",
      desktop: "Ctrl+Alt+M",
    });
    reserveCaptureChord(status);
    expect(globalShortcut()).toBeNull();
    // Read again: the answer does not change with what is reserved.
    reserveCaptureChord(status);
    expect(captureShortcutState(status).kind).toBe("clash");
    expect(bindingFor("composer.modelPicker")).toBe("mod+alt+m");
  });

  it("claims nothing while the desktop has not answered, declined, or named unreadable keys", () => {
    for (const [status, kind] of [
      [wayland({ state: "pending" }), "pending"],
      [wayland(null), "pending"],
      [wayland(null, "declined"), "unavailable"],
      [wayland(null, "portal_unavailable"), "unavailable"],
      [wayland({ state: "bound", trigger: "Print", chord: null, verified: false }), "unverified"],
    ] as const) {
      setGlobalShortcut("mod+shift+alt+c");
      expect(captureShortcutState(status).kind).toBe(kind);
      reserveCaptureChord(status);
      expect(globalShortcut()).toBeNull();
    }
  });

  it("holds nothing in rein for keys no rein command can use", () => {
    const status = wayland({
      state: "bound",
      trigger: "Super+Shift+C",
      chord: null,
      verified: true,
    });
    expect(captureShortcutState(status)).toEqual({
      kind: "live",
      chord: null,
      desktop: "Super+Shift+C",
    });
    reserveCaptureChord(status);
    expect(globalShortcut()).toBeNull();
  });
});
