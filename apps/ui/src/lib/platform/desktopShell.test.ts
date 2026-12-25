import { afterEach, describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetBinding } from "@/lib/keybindings";
import { isQuitShortcut } from "./desktopShell";

await ensureNamespaces(["commands", "settings"]);

const ctrlQ = {
  key: "q",
  code: "KeyQ",
  ctrlKey: true,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  defaultPrevented: false,
  repeat: false,
};

afterEach(() => resetBinding("thread.new"));

describe("the desktop quit shortcut", () => {
  it("is Ctrl+Q on Windows and Linux", () => {
    expect(isQuitShortcut(ctrlQ, false)).toBe(true);
  });

  it("is the layout's own Q, never select all on AZERTY", () => {
    expect(isQuitShortcut({ ...ctrlQ, key: "a" }, false)).toBe(false);
    expect(isQuitShortcut({ ...ctrlQ, code: "KeyA" }, false)).toBe(true);
  });

  it("is left to the app menu on macOS", () => {
    expect(isQuitShortcut({ ...ctrlQ, ctrlKey: false, metaKey: true }, true)).toBe(false);
    expect(isQuitShortcut(ctrlQ, true)).toBe(false);
  });

  it("needs exactly Ctrl and Q", () => {
    expect(isQuitShortcut({ ...ctrlQ, shiftKey: true }, false)).toBe(false);
    expect(isQuitShortcut({ ...ctrlQ, altKey: true }, false)).toBe(false);
    expect(isQuitShortcut({ ...ctrlQ, ctrlKey: false }, false)).toBe(false);
    expect(isQuitShortcut({ ...ctrlQ, key: "w", code: "KeyW" }, false)).toBe(false);
  });

  it("leaves a key the terminal took, and a held key's repeats, alone", () => {
    expect(isQuitShortcut({ ...ctrlQ, defaultPrevented: true }, false)).toBe(false);
    expect(isQuitShortcut({ ...ctrlQ, repeat: true }, false)).toBe(false);
  });

  it("gives way to a command someone bound to Ctrl+Q", () => {
    expect(rebind("thread.new", "mod+q")).toEqual({ ok: true });
    expect(isQuitShortcut(ctrlQ, false)).toBe(false);
  });
});
