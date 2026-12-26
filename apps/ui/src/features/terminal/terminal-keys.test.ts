import { describe, expect, it } from "vitest";

import { controlCode, type TerminalPlatform, terminalKeyAction } from "./terminal-keys";

type Mods = "ctrl" | "meta" | "shift" | "alt";

function press(key: string, mods: Mods[], platform: TerminalPlatform, selected = false) {
  return terminalKeyAction(
    {
      key,
      code: "",
      ctrlKey: mods.includes("ctrl"),
      metaKey: mods.includes("meta"),
      shiftKey: mods.includes("shift"),
      altKey: mods.includes("alt"),
    },
    platform,
    selected,
  );
}

describe("terminal keys", () => {
  it("uses only Cmd on a Mac, so Ctrl+C and Ctrl+V reach the shell", () => {
    expect(press("c", ["meta"], "apple", true)).toBe("copy");
    expect(press("v", ["meta"], "apple")).toBe("paste");
    expect(press("f", ["meta"], "apple")).toBe("find");
    for (const key of ["c", "v", "f"]) expect(press(key, ["ctrl"], "apple", true)).toBeNull();
  });

  it("copies with Ctrl+C only while text is selected, and always with Shift", () => {
    for (const platform of ["windows", "other"] as const) {
      expect(press("c", ["ctrl"], platform, true)).toBe("copyOnce");
      expect(press("c", ["ctrl"], platform)).toBeNull();
      expect(press("C", ["ctrl", "shift"], platform)).toBe("copy");
    }
  });

  it("pastes on Ctrl+V on Windows and leaves it to the shell on Linux", () => {
    expect(press("v", ["ctrl"], "windows")).toBe("paste");
    expect(press("v", ["ctrl"], "other")).toBeNull();
    expect(press("V", ["ctrl", "shift"], "other")).toBe("paste");
    expect(press("V", ["ctrl", "shift"], "windows")).toBe("paste");
  });

  it("keeps Ctrl+F for the shell and finds with Ctrl+Shift+F", () => {
    expect(press("f", ["ctrl"], "other")).toBeNull();
    expect(press("F", ["ctrl", "shift"], "other")).toBe("find");
  });

  it("lets a chord with Alt through", () => {
    expect(press("c", ["ctrl", "alt"], "other", true)).toBeNull();
    expect(press("v", ["meta", "alt"], "apple")).toBeNull();
  });

  it("knows the letter under a layout that types another script", () => {
    const key = { ctrlKey: true, metaKey: false, altKey: false, shiftKey: false };
    expect(terminalKeyAction({ ...key, key: "с", code: "KeyC" }, "windows", true)).toBe("copyOnce");
    // A Latin layout's own letter wins over the key's place.
    expect(terminalKeyAction({ ...key, key: "j", code: "KeyC" }, "windows", true)).toBeNull();
  });

  it("maps a character to its control code", () => {
    const codes = ["c", "C", "d", "z", " ", "@", "[", "\\", "]", "^", "_", "/", "?", "8"];
    expect(codes.map(controlCode)).toEqual([
      ..."\x03\x03\x04\x1a\x00\x00\x1b\x1c\x1d\x1e\x1f\x1f\x7f\x7f",
    ]);
    expect(controlCode("é")).toBeNull();
    expect(controlCode("\r")).toBeNull();
  });
});
