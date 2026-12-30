// @vitest-environment jsdom
import { describe, expect, it } from "vitest";

import { chordFromEvent } from "./keybindings";

describe("Ctrl+Alt in Firefox on Windows, which answers for AltGr as well", () => {
  const reported = {
    code: "KeyG",
    key: "g",
    metaKey: false,
    ctrlKey: true,
    shiftKey: false,
    altKey: true,
    getModifierState: () => true,
  };
  const key = (type: "keydown" | "keyup", init: KeyboardEventInit) =>
    window.dispatchEvent(new KeyboardEvent(type, init));

  it("is told from AltGr by the Alt key that went down", () => {
    key("keydown", { key: "Alt", code: "AltLeft", ctrlKey: true, altKey: true });
    expect(chordFromEvent(reported)).toMatchObject({ mod: true, alt: true, key: "g" });
    key("keyup", { key: "Alt", code: "AltLeft", ctrlKey: true });
    // Windows presses Ctrl itself for AltGr; the key still says what it is.
    key("keydown", { key: "Control", code: "ControlLeft", ctrlKey: true });
    key("keydown", { key: "AltGraph", code: "AltRight", ctrlKey: true, altKey: true });
    expect(chordFromEvent(reported)).toBeNull();
    key("keyup", { key: "AltGraph", code: "AltRight" });
  });

  it("does not stay held after the window was left with it", () => {
    key("keydown", { key: "Alt", code: "AltLeft", altKey: true });
    window.dispatchEvent(new Event("blur"));
    expect(chordFromEvent(reported)).toBeNull();
  });
});
