import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  bindingFor,
  COMMANDS,
  chordFromEvent,
  chordKeys,
  chordText,
  eventKey,
  formatChord,
  matchCommand,
  parseChord,
  rebind,
  resetAllBindings,
  resetBinding,
} from "./keybindings";

const press = (code: string, key: string, mods: Partial<KeyboardEvent> = {}) => ({
  code,
  key,
  metaKey: false,
  ctrlKey: true,
  shiftKey: false,
  altKey: false,
  ...mods,
});

describe("keybindings", () => {
  beforeEach(() => resetAllBindings());

  it("binds every command to a unique Cmd/Ctrl chord", () => {
    const seen = new Set<string>();
    for (const command of COMMANDS) {
      const chord = parseChord(command.binding);
      expect(chord && formatChord(chord), command.id).toBe(command.binding);
      expect(seen.has(command.binding), `${command.id} duplicates ${command.binding}`).toBe(false);
      seen.add(command.binding);
    }
  });

  it("refuses chords without Cmd or Ctrl, except the composer's Option+Up", () => {
    expect(chordFromEvent(press("KeyT", "t", { ctrlKey: false }))).toBeNull();
    expect(parseChord("shift+t")).toBeNull();
    expect(parseChord("t")).toBeNull();
    expect(rebind("terminal.toggle", "t")).toEqual({
      ok: false,
      reason: "Shortcuts need Cmd or Ctrl plus a key.",
    });
    // Option alone is allowed to parse so the composer can offer Alt+Up, but
    // only the command that opted in may bind it.
    const bareAlt = parseChord("alt+arrowup");
    expect(bareAlt && formatChord(bareAlt)).toBe("alt+arrowup");
    expect(rebind("terminal.toggle", "alt+t")).toEqual({
      ok: false,
      reason: "Shortcuts need Cmd or Ctrl plus a key.",
    });
    const optionUp = chordFromEvent(press("ArrowUp", "ArrowUp", { ctrlKey: false, altKey: true }));
    expect(optionUp && matchCommand(optionUp)).toBe("thread.editQueuedMessage");
  });

  it("binds the queue shortcuts", () => {
    expect(bindingFor("thread.steerQueuedMessage")).toBe("mod+shift+enter");
    expect(bindingFor("thread.editQueuedMessage")).toBe("alt+arrowup");
    const steer = chordFromEvent(press("Enter", "Enter", { shiftKey: true }));
    expect(steer && matchCommand(steer)).toBe("thread.steerQueuedMessage");
    expect(rebind("thread.editQueuedMessage", "alt+arrowdown")).toEqual({ ok: true });
    expect(bindingFor("thread.editQueuedMessage")).toBe("alt+arrowdown");
  });

  it("reads the physical key so Shift and Option do not change the match", () => {
    expect(eventKey({ code: "KeyB", key: "∫" })).toBe("b");
    expect(eventKey({ code: "Slash", key: "?" })).toBe("/");
    expect(eventKey({ code: "Digit1", key: "!" })).toBe("1");
    expect(eventKey({ code: "Backquote", key: "`" })).toBe("`");
    expect(eventKey({ code: "ShiftLeft", key: "Shift" })).toBeNull();
    const chord = chordFromEvent(
      press("KeyB", "∫", { altKey: true, metaKey: true, ctrlKey: false }),
    );
    expect(chord && matchCommand(chord)).toBe("panel.toggle");
    const help = chordFromEvent(press("Slash", "/"));
    expect(help && matchCommand(help)).toBe("shortcuts.open");
  });

  it("rebinds, rejects conflicts, and resets", () => {
    expect(rebind("terminal.toggle", "mod+k")).toEqual({
      ok: false,
      reason: "Already used by “Search or run”.",
    });
    expect(rebind("terminal.toggle", "mod+shift+t")).toEqual({ ok: true });
    expect(bindingFor("terminal.toggle")).toBe("mod+shift+t");
    const chord = chordFromEvent(press("KeyT", "T", { shiftKey: true }));
    expect(chord && matchCommand(chord)).toBe("terminal.toggle");
    resetBinding("terminal.toggle");
    expect(bindingFor("terminal.toggle")).toBe("mod+`");
  });

  it("formats keycaps per platform", () => {
    expect(chordKeys("mod+shift+n", false)).toEqual(["Ctrl", "Shift", "N"]);
    expect(chordKeys("mod+alt+b", true)).toEqual(["⌘", "⌥", "B"]);
    expect(chordText("mod+enter", false)).toBe("Ctrl+↵");
    expect(chordText("mod+shift+n", true)).toBe("⌘⇧N");
  });

  it("opens the thread permission picker on mod+shift+a", () => {
    expect(bindingFor("thread.permissions")).toBe("mod+shift+a");
    const chord = chordFromEvent(press("KeyA", "A", { shiftKey: true }));
    expect(chord && matchCommand(chord)).toBe("thread.permissions");
    // T3's thread shortcuts: settle toggles, pin toggles, mod+z undoes.
    expect(bindingFor("thread.settle")).toBe("mod+shift+s");
    expect(bindingFor("thread.pin")).toBe("mod+alt+p");
    expect(bindingFor("thread.undo")).toBe("mod+z");
  });
});

describe("a saved binding on a chord that became another command's default", () => {
  const f = (code: string) => ({ ...press(code, code, { shiftKey: true }), type: "keydown" });

  it("moves Focus terminal controls to its next free fallback everywhere", async () => {
    // Saved before "Focus terminal controls" took Ctrl+Shift+F6 as its default.
    const saved = JSON.stringify({ "sidebar.toggle": "mod+shift+f6" });
    vi.stubGlobal("window", {
      localStorage: { getItem: () => saved, setItem: () => undefined },
    });
    vi.resetModules();
    try {
      const keys = await import("./keybindings");
      const controls = await import("@/features/terminal/focus-controls");
      expect(keys.bindingFor("sidebar.toggle")).toBe("mod+shift+f6");
      expect(keys.bindingFor("terminal.focusControls")).toBe("mod+shift+f7");
      expect(keys.defaultTakenBy("terminal.focusControls")).toEqual({
        binding: "mod+shift+f6",
        by: "sidebar.toggle",
      });
      // Matching: F6 runs the saved command, F7 the terminal one.
      const f6 = keys.chordFromEvent(f("F6"));
      const f7 = keys.chordFromEvent(f("F7"));
      expect(f6 ? keys.matchCommand(f6) : null).toBe("sidebar.toggle");
      expect(f7 ? keys.matchCommand(f7) : null).toBe("terminal.focusControls");
      // The hint, aria-keyshortcuts and xterm's pass-through all follow.
      expect(controls.focusControlsText()).toBe("Ctrl+Shift+F7");
      expect(controls.focusControlsHint().text).toBe("Ctrl+Shift+F7 to reach terminal controls");
      expect(keys.ariaKeyShortcut(keys.bindingFor("terminal.focusControls"))).toBe(
        "Control+Shift+F7",
      );
      expect(controls.isFocusControlsChord(f("F7") as KeyboardEvent)).toBe(true);
      expect(controls.isFocusControlsChord(f("F6") as KeyboardEvent)).toBe(false);
      // Other defaults are untouched.
      expect(keys.bindingFor("terminal.toggle")).toBe("mod+`");
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  });

  it("is unbound only when every fallback is taken, and then says where to set it", async () => {
    // The same module instance focus-controls reads (an earlier test reset
    // the module registry).
    const keys = await import("./keybindings");
    const controls = await import("@/features/terminal/focus-controls");
    // Free F6, F7 and F8 by moving the command, give them away, then reset it.
    expect(keys.rebind("terminal.focusControls", "mod+shift+f9")).toEqual({ ok: true });
    expect(keys.rebind("sidebar.toggle", "mod+shift+f6")).toEqual({ ok: true });
    expect(keys.rebind("panel.toggle", "mod+shift+f7")).toEqual({ ok: true });
    keys.resetBinding("terminal.focusControls");
    expect(keys.bindingFor("terminal.focusControls")).toBe("mod+shift+f8");
    expect(keys.rebind("terminal.focusControls", "mod+shift+f9")).toEqual({ ok: true });
    expect(keys.rebind("view.toggle", "mod+shift+f8")).toEqual({ ok: true });
    keys.resetBinding("terminal.focusControls");
    expect(keys.bindingFor("terminal.focusControls")).toBe("");
    expect(controls.focusControlsText()).toBe("");
    expect(controls.focusControlsHint().text).toBe(
      "Shift+Tab to reach terminal controls · set a shortcut in Settings → Shortcuts",
    );
    keys.resetAllBindings();
  });

  it("uses the person's own binding over any default", () => {
    expect(rebind("terminal.focusControls", "mod+alt+o")).toEqual({ ok: true });
    expect(bindingFor("terminal.focusControls")).toBe("mod+alt+o");
    const chord = chordFromEvent(press("KeyO", "o", { altKey: true }));
    expect(chord ? matchCommand(chord) : null).toBe("terminal.focusControls");
  });

  it("gives no command a default or fallback that another one uses", () => {
    const all = COMMANDS.flatMap((command) => [command.binding, ...(command.fallbacks ?? [])]);
    expect(new Set(all).size).toBe(all.length);
  });
});

describe("shortcuts in a browser tab (ADR-098)", () => {
  const tauri = { __TAURI_INTERNALS__: { invoke: () => Promise.resolve(null) } };
  function storage(saved: string | null = null) {
    return { localStorage: { getItem: () => saved, setItem: () => undefined } };
  }

  async function keybindingsIn(window: object) {
    vi.stubGlobal("window", window);
    vi.resetModules();
    return import("./keybindings");
  }

  it("gives every default the browser keeps for itself a browser chord", async () => {
    const keys = await keybindingsIn(storage());
    const used = new Set<string>();
    for (const command of keys.COMMANDS) {
      const binding = keys.defaultBinding(command);
      expect(keys.BROWSER_RESERVED.has(binding), `${command.id}: ${binding}`).toBe(false);
      expect(used.has(binding), `${command.id}: ${binding} is taken`).toBe(false);
      used.add(binding);
    }
    expect(keys.bindingFor("thread.new")).toBe("mod+shift+o");
    expect(keys.bindingFor("nav.pulls")).toBe("mod+shift+g");
    expect(keys.bindingFor("nav.issues")).toBe("mod+shift+x");
    vi.unstubAllGlobals();
  });

  it("keeps the desktop's defaults in the desktop shell", async () => {
    const keys = await keybindingsIn({ ...storage(), ...tauri });
    expect(keys.bindingFor("thread.new")).toBe("mod+shift+n");
    expect(keys.bindingFor("nav.issues")).toBe("mod+shift+i");
    vi.unstubAllGlobals();
  });

  it("matches the browser chord, which the palette and menus show", async () => {
    const keys = await keybindingsIn(storage());
    const chord = keys.chordFromEvent(press("KeyO", "O", { shiftKey: true }));
    expect(chord ? keys.matchCommand(chord) : null).toBe("thread.new");
    expect(keys.chordText(keys.bindingFor("thread.new"), false)).toBe("Ctrl+Shift+O");
    vi.unstubAllGlobals();
  });

  it("refuses a reserved chord in Settings, only in a browser", async () => {
    const browser = await keybindingsIn(storage());
    expect(browser.rebind("nav.usage", "mod+t")).toMatchObject({ ok: false });
    const desktop = await keybindingsIn({ ...storage(), ...tauri });
    expect(desktop.rebind("nav.usage", "mod+t")).toEqual({ ok: true });
    vi.unstubAllGlobals();
  });

  it("resets a browser default to the browser chord", async () => {
    const keys = await keybindingsIn(storage(JSON.stringify({ "thread.new": "mod+shift+y" })));
    expect(keys.isCustomized("thread.new")).toBe(true);
    keys.resetBinding("thread.new");
    expect(keys.bindingFor("thread.new")).toBe("mod+shift+o");
    expect(keys.rebind("thread.new", "mod+shift+o")).toEqual({ ok: true });
    expect(keys.isCustomized("thread.new")).toBe(false);
    vi.unstubAllGlobals();
  });
});
