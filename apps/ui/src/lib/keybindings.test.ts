import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "./i18n";
import { rebind } from "./keybindingLabels";
import {
  bindingFor,
  COMMANDS,
  chordFromEvent,
  chordKeys,
  chordText,
  commandForBinding,
  eventKey,
  formatChord,
  isAltGraph,
  matchCommand,
  parseChord,
  physicalKey,
  reloadKeybindings,
  resetAllBindings,
  resetBinding,
} from "./keybindings";

await ensureNamespaces(["commands", "settings"]);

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

  it("follows the layout's letters and punctuation, and the place where it has none", () => {
    const run = (code: string, key: string, mods: Partial<KeyboardEvent> = {}) => {
      const chord = chordFromEvent(press(code, key, mods));
      return chord && formatChord(chord);
    };
    // AZERTY: select all sits where QWERTY has Q, and "," where it has M.
    expect(run("KeyQ", "a")).toBe("mod+a");
    expect(run("KeyA", "q")).toBe("mod+q");
    expect(run("KeyM", ",")).toBe("mod+,");
    expect(run("Semicolon", "m")).toBe("mod+m");
    // Its digits need Shift, and some of those keys type punctuation.
    expect(run("Digit1", "&")).toBe("mod+1");
    expect(run("Digit4", "'")).toBe("mod+4");
    expect(run("Digit6", "-")).toBe("mod+6");
    // Dvorak: paste is not Stop, and the palette is on its own K.
    const paste = chordFromEvent(press("Period", "v"));
    expect(paste && matchCommand(paste)).toBeNull();
    const palette = chordFromEvent(press("KeyV", "k"));
    expect(palette && matchCommand(palette)).toBe(commandForBinding("mod+k"));
    expect(run("KeyW", ",")).toBe("mod+,");
    // QWERTZ.
    expect(run("KeyZ", "y")).toBe("mod+y");
    // No Latin letter, a dead key, or a character Option made: the place.
    expect(run("KeyK", "л")).toBe("mod+k");
    expect(run("BracketLeft", "Dead")).toBe("mod+[");
    expect(run("KeyB", "∫", { altKey: true })).toBe("mod+alt+b");
    expect(run("Slash", "?", { shiftKey: true })).toBe("mod+shift+/");
    expect(run("Period", ">", { shiftKey: true })).toBe("mod+shift+.");
    // Shift changes a letter's case only.
    expect(run("KeyV", "K", { shiftKey: true })).toBe("mod+shift+k");
    // A global shortcut on macOS is registered by place.
    const placed = chordFromEvent(press("KeyQ", "a"), physicalKey);
    expect(placed && formatChord(placed)).toBe("mod+q");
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

  it("binds the composer's picker chords, stash and start in background (ADR-119)", () => {
    // T3's Cmd+Shift+E/G/X; M and H are rein's Tools and inbox, so they move.
    const expected = {
      "composer.modelPicker": "mod+alt+m",
      "composer.effortPicker": "mod+shift+e",
      "composer.branch": "mod+shift+g",
      "composer.workspaceMode": "mod+shift+x",
      "composer.hostPicker": "mod+shift+alt+h",
      "composer.stash": "mod+s",
      "composer.startInBackground": "mod+alt+enter",
    } as const;
    for (const [id, binding] of Object.entries(expected)) {
      expect(bindingFor(id as keyof typeof expected)).toBe(binding);
    }
    expect(bindingFor("nav.tools")).toBe("mod+shift+m");
    expect(bindingFor("nav.inbox")).toBe("mod+shift+h");
    const chord = chordFromEvent(press("Enter", "Enter", { altKey: true }));
    expect(chord && matchCommand(chord)).toBe("composer.startInBackground");
    // Plain Cmd/Ctrl+Enter is still Approve (and the composer's send).
    const send = chordFromEvent(press("Enter", "Enter"));
    expect(send && matchCommand(send)).toBe("approval.approve");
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
    const labels = await import("./keybindingLabels");
    const controls = await import("@/features/terminal/focus-controls");
    // Free F6, F7 and F8 by moving the command, give them away, then reset it.
    expect(labels.rebind("terminal.focusControls", "mod+shift+f9")).toEqual({ ok: true });
    expect(labels.rebind("sidebar.toggle", "mod+shift+f6")).toEqual({ ok: true });
    expect(labels.rebind("panel.toggle", "mod+shift+f7")).toEqual({ ok: true });
    keys.resetBinding("terminal.focusControls");
    expect(keys.bindingFor("terminal.focusControls")).toBe("mod+shift+f8");
    expect(labels.rebind("terminal.focusControls", "mod+shift+f9")).toEqual({ ok: true });
    expect(labels.rebind("view.toggle", "mod+shift+f8")).toEqual({ ok: true });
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

describe("shortcuts in the hosted web app (ADR-098)", () => {
  const tauri = {
    __TAURI_INTERNALS__: { invoke: () => Promise.resolve(null), transformCallback: () => 0 },
  };
  function storage(saved: string | null = null) {
    let held = saved;
    const setItem = (_key: string, text: string) => {
      held = text;
    };
    return {
      localStorage: { getItem: () => held, setItem },
      location: { origin: "https://relay.example", protocol: "https:" },
    };
  }

  async function keybindingsIn(window: object, hosted = true) {
    vi.stubGlobal("window", window);
    vi.unstubAllEnvs();
    if (hosted) vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    vi.resetModules();
    const [keys, labels] = await Promise.all([
      import("./keybindings"),
      import("./keybindingLabels"),
    ]);
    return { ...keys, rebind: labels.rebind };
  }

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.unstubAllEnvs();
  });

  it("gives every command a default outside the denylist, unique, on every platform", async () => {
    const keys = await keybindingsIn(storage());
    const used = new Map<string, string>();
    for (const command of keys.COMMANDS) {
      const binding = keys.defaultBinding(command);
      const chord = keys.parseChord(binding);
      expect(chord && keys.formatChord(chord), `${command.id}: ${binding}`).toBe(binding);
      expect(keys.BROWSER_DENIED.has(binding), `${command.id}: ${binding}`).toBe(false);
      for (const fallback of command.fallbacks ?? []) {
        expect(keys.BROWSER_DENIED.has(fallback), `${command.id}: ${fallback}`).toBe(false);
      }
      expect(used.get(binding), `${command.id}: ${binding} is taken`).toBeUndefined();
      used.set(binding, command.id);
      expect(keys.bindingFor(command.id)).toBe(binding);
    }
    // A command moves only when its own default is denied, and its web chord
    // is no other command's desktop default either.
    const desktop = new Set(keys.COMMANDS.map((command) => command.binding));
    for (const command of keys.COMMANDS) {
      if (!command.webBinding) continue;
      expect(keys.BROWSER_DENIED.has(command.binding), command.id).toBe(true);
      expect(desktop.has(command.webBinding), command.id).toBe(false);
      expect(keys.BROWSER_PREVENTABLE.has(command.webBinding), command.id).toBe(false);
    }
    expect([...keys.BROWSER_PREVENTABLE].filter((chord) => keys.BROWSER_DENIED.has(chord))).toEqual(
      [],
    );
  });

  it("moves the commands whose chords a browser keeps or uses", async () => {
    const keys = await keybindingsIn(storage());
    expect(keys.bindingFor("thread.new")).toBe("mod+shift+alt+n");
    expect(keys.bindingFor("nav.pulls")).toBe("mod+shift+alt+p");
    expect(keys.bindingFor("nav.issues")).toBe("mod+shift+alt+x");
    expect(keys.bindingFor("thread.reply")).toBe("mod+'");
    expect(keys.bindingFor("composer.attach")).toBe("mod+shift+'");
    expect(keys.bindingFor("panel.subagents")).toBe("mod+\\");
    expect(keys.bindingFor("terminal.toggle")).toBe("mod+shift+.");
    expect(keys.bindingFor("panel.toggle")).toBe("mod+shift+alt+b");
    // Find Previous in a browser.
    expect(keys.bindingFor("composer.branch")).toBe("mod+shift+alt+g");
  });

  it("keeps the desktop's defaults in the desktop shell and in a build served at the root", async () => {
    // The desktop shell, even with the hosted flag; a root build without it.
    for (const [window, hosted] of [
      [{ ...storage(), ...tauri }, true],
      [storage(), false],
    ] as const) {
      const keys = await keybindingsIn(window, hosted);
      expect(keys.bindingFor("thread.new")).toBe("mod+shift+n");
      expect(keys.bindingFor("nav.issues")).toBe("mod+shift+i");
      expect(keys.bindingFor("thread.reply")).toBe("mod+l");
    }
  });

  it("matches the web chord, which the palette and menus show", async () => {
    const keys = await keybindingsIn(storage());
    const chord = keys.chordFromEvent(press("KeyN", "N", { shiftKey: true, altKey: true }));
    expect(chord ? keys.matchCommand(chord) : null).toBe("thread.new");
    expect(keys.chordText(keys.bindingFor("thread.new"), false)).toBe("Ctrl+Alt+Shift+N");
    expect(keys.chordText(keys.bindingFor("thread.new"), true)).toBe("⌘⌥⇧N");
    const quote = keys.chordFromEvent(press("Quote", "'"));
    expect(quote ? keys.matchCommand(quote) : null).toBe("thread.reply");
    const backslash = keys.chordFromEvent(press("Backslash", "\\"));
    expect(backslash ? keys.matchCommand(backslash) : null).toBe("panel.subagents");
    const period = keys.chordFromEvent(press("Period", ">", { shiftKey: true }));
    expect(period ? keys.matchCommand(period) : null).toBe("terminal.toggle");
  });

  it("refuses reserved and conflicting chords in Settings, only in the hosted app", async () => {
    const hosted = await keybindingsIn(storage());
    for (const chord of [
      "mod+t",
      "mod+l",
      "mod+r",
      "mod+shift+o",
      "mod+shift+g",
      "mod+j",
      "mod+u",
    ]) {
      expect(hosted.rebind("nav.usage", chord), chord).toMatchObject({ ok: false });
    }
    const root = await keybindingsIn(storage(), false);
    expect(root.rebind("nav.usage", "mod+t")).toEqual({ ok: true });
    const desktop = await keybindingsIn({ ...storage(), ...tauri });
    expect(desktop.rebind("nav.usage", "mod+t")).toEqual({ ok: true });
  });

  it("claims a browser action's chord only in the hosted app", async () => {
    const hosted = await keybindingsIn(storage());
    expect(hosted.claimsBrowserChord("mod+p")).toBe(true);
    expect(hosted.claimsBrowserChord("mod+z")).toBe(false);
    const root = await keybindingsIn(storage(), false);
    expect(root.claimsBrowserChord("mod+p")).toBe(false);
  });

  it("resets a moved default to the web chord", async () => {
    const keys = await keybindingsIn(storage(JSON.stringify({ "thread.new": "mod+shift+y" })));
    expect(keys.isCustomized("thread.new")).toBe(true);
    keys.resetBinding("thread.new");
    expect(keys.bindingFor("thread.new")).toBe("mod+shift+alt+n");
    expect(keys.rebind("thread.new", "mod+shift+alt+n")).toEqual({ ok: true });
    expect(keys.isCustomized("thread.new")).toBe(false);
  });
});

describe("bindings a newer version saved", () => {
  const KEY = "rein.keybindings";
  const saved = () => JSON.parse(window.localStorage.getItem(KEY) ?? "{}");
  const newer = {
    "thread.teleport": "mod+shift+y",
    "nav.usage": "leader>u",
    "theme.toggle": { chord: "mod+t" },
  };
  beforeEach(() => {
    const values = new Map([[KEY, JSON.stringify(newer)]]);
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => values.get(key) ?? null,
        setItem: (key: string, value: string) => void values.set(key, value),
      },
    });
    reloadKeybindings();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    resetAllBindings();
  });

  it("run nothing here, and survive an edit and a reset of another shortcut", () => {
    expect(bindingFor("nav.usage")).toBe("mod+shift+u");
    expect(commandForBinding("mod+shift+y")).toBeNull();
    expect(rebind("terminal.toggle", "mod+shift+y")).toEqual({ ok: true });
    expect(saved()).toEqual({ ...newer, "terminal.toggle": "mod+shift+y" });
    resetBinding("terminal.toggle");
    expect(saved()).toEqual(newer);
  });

  it("give way to a chord chosen here for the same command", () => {
    expect(rebind("nav.usage", "mod+shift+y")).toEqual({ ok: true });
    expect(saved()).toEqual({ ...newer, "nav.usage": "mod+shift+y" });
  });
});

describe("AltGr", () => {
  const press = {
    code: "Enter",
    key: "Enter",
    metaKey: false,
    ctrlKey: true,
    shiftKey: false,
    altKey: true,
    getModifierState: (key: string) => key === "AltGraph",
  };

  it("makes no chord of the Ctrl and Alt it is reported as; the two keys themselves do", () => {
    expect(chordFromEvent(press)).toBeNull();
    const pressed = chordFromEvent({ ...press, getModifierState: () => false });
    expect(pressed && matchCommand(pressed)).toBe("composer.startInBackground");
  });

  it("is not a Mac's Option key, which Firefox reports the same way", () => {
    expect(isAltGraph(press, true)).toBe(false);
    expect(isAltGraph(press, false)).toBe(true);
  });
});
