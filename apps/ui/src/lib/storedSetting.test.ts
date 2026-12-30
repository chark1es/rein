// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { toggleFavorite } from "@/features/models/favorites";
import {
  getNotificationSettings,
  reloadNotificationSettings,
  setNotificationSetting,
} from "@/features/notifications/settings";
import { getProjectsState, setProjectSort, setThreadSort } from "@/features/projects/store";
import { removeMachineHere } from "@/features/remote/removedMachines";
import { toggleGroup } from "@/features/threads/groups";
import {
  applyRebind,
  bindingFor,
  chordTakenFrom,
  commandRunBy,
  reloadKeybindings,
  resetAllBindings,
  resetBinding,
} from "@/lib/keybindings";
import { changeKey, readKey } from "@/lib/sharedKey";
import { noteKeptComputer } from "@/lib/store/keptComputers";
import { writeMachineColor } from "@/lib/store/machines";
import { noteRefusal } from "@/lib/store/refusals";
import { storedSetting } from "@/lib/storedSetting";
import {
  reloadThreadRowLayout,
  setThreadRowItem,
  THREAD_ROW_LAYOUT_KEY,
} from "@/lib/threadRowLayout";
import {
  reloadToolCallModes,
  setThreadToolCallMode,
  THREAD_TOOL_CALL_MODES_KEY,
  threadToolCallOverride,
} from "@/lib/toolCallMode";

/** Another tab writes `value` under `key`; its storage event comes later, if ever. */
function otherTabWrites(key: string, value: unknown): void {
  window.localStorage.setItem(key, JSON.stringify(value));
}

function stored(key: string): unknown {
  const raw = window.localStorage.getItem(key);
  return raw === null ? null : JSON.parse(raw);
}

const numbers = (raw: string | null) => JSON.parse(raw ?? "{}") as Record<string, number>;

/** Storage refuses every call of one kind until the answer is restored. */
const refuse = (call: "getItem" | "setItem") =>
  vi.spyOn(Storage.prototype, call).mockImplementation(() => {
    throw new Error("the disk is busy");
  });

beforeEach(() => {
  window.localStorage.clear();
  reloadKeybindings();
  reloadNotificationSettings();
  reloadThreadRowLayout();
  reloadToolCallModes();
});

afterEach(() => {
  vi.restoreAllMocks();
  window.localStorage.clear();
});

describe("storedSetting", () => {
  function counter(key: string) {
    let changes = 0;
    const setting = storedSetting<Record<string, number>>({
      key,
      parse: numbers,
      onChange: () => {
        changes += 1;
      },
    });
    return { setting, changes: () => changes };
  }

  it("keeps another tab's change when this tab changes another field", () => {
    const tabA = counter("test.record");
    const tabB = counter("test.record");
    tabA.setting.update((latest) => ({ ...latest, a: 1 }));
    // Tab B loaded before A's write and has not heard of it.
    tabB.setting.update((latest) => ({ ...latest, b: 2 }));
    expect(stored("test.record")).toEqual({ a: 1, b: 2 });
  });

  it("takes up another tab's write from its storage event", () => {
    const tab = counter("test.event");
    otherTabWrites("test.event", { a: 3 });
    window.dispatchEvent(new StorageEvent("storage", { key: "test.event" }));
    expect(tab.setting.get()).toEqual({ a: 3 });
    expect(tab.changes()).toBe(1);
    // Someone else's key changes nothing here.
    window.dispatchEvent(new StorageEvent("storage", { key: "test.other" }));
    expect(tab.changes()).toBe(1);
  });

  it("keeps a change storage refused for the session, and builds on it", () => {
    const { setting } = counter("test.refused");
    const full = refuse("setItem");
    setting.update((latest) => ({ ...latest, a: 1 }));
    expect(setting.get()).toEqual({ a: 1 });
    full.mockRestore();
    setting.update((latest) => ({ ...latest, b: 2 }));
    expect(stored("test.refused")).toEqual({ a: 1, b: 2 });
  });

  it("saves all or nothing: a refused change is not made", () => {
    const { setting } = counter("test.saved");
    expect(setting.save((latest) => ({ ...latest, a: 1 }))).toBe(true);
    const full = refuse("setItem");
    expect(setting.save((latest) => ({ ...latest, b: 2 }))).toBe(false);
    expect(setting.get()).toEqual({ a: 1 });
    expect(setting.isStored()).toBe(true);
    // What was taken for the session goes along with the next save that works.
    setting.update((latest) => ({ ...latest, c: 3 }));
    expect(setting.isStored()).toBe(false);
    full.mockRestore();
    expect(setting.save((latest) => ({ ...latest, b: 2 }))).toBe(true);
    expect(stored("test.saved")).toEqual({ a: 1, b: 2, c: 3 });
    expect(setting.isStored()).toBe(true);
  });
});

describe("a store that does not say what it holds", () => {
  it("is not taken for an empty one: nothing is written over what is there", () => {
    window.localStorage.setItem("test.unread", '{"a":1,"b":2}');
    const busy = refuse("getItem");
    const setting = storedSetting({
      key: "test.unread",
      parse: numbers,
      onChange: () => undefined,
    });
    expect(setting.save((latest) => ({ ...latest, c: 3 }))).toBe(false);
    expect(setting.get()).toEqual({});
    // Taken for this session, it is shown, and goes on top of the rest later.
    setting.update((latest) => ({ ...latest, b: 5 }));
    expect(setting.get()).toEqual({ b: 5 });
    expect(setting.isStored()).toBe(false);
    busy.mockRestore();
    expect(stored("test.unread")).toEqual({ a: 1, b: 2 });
    setting.update((latest) => ({ ...latest, d: 4 }));
    expect(stored("test.unread")).toEqual({ a: 1, b: 5, d: 4 });
    expect(setting.get()).toEqual({ a: 1, b: 5, d: 4 });
    expect(setting.isStored()).toBe(true);
  });

  it("keeps the shortcuts that are bound when one is changed then", () => {
    otherTabWrites("rein.keybindings", { "thread.new": "mod+shift+u" });
    const busy = refuse("getItem");
    expect(applyRebind("palette.toggle", "mod+shift+y")).toEqual({ ok: true });
    busy.mockRestore();
    expect(bindingFor("palette.toggle")).toBe("mod+shift+y");
    expect(stored("rein.keybindings")).toEqual({ "thread.new": "mod+shift+u" });
    expect(applyRebind("theme.toggle", "mod+alt+y")).toEqual({ ok: true });
    expect(stored("rein.keybindings")).toEqual({
      "thread.new": "mod+shift+u",
      "palette.toggle": "mod+shift+y",
      "theme.toggle": "mod+alt+y",
    });
  });

  it("gives a shortcut chosen then to the command that has it, and never runs both", () => {
    otherTabWrites("rein.keybindings", { "approval.approve": "mod+shift+y" });
    const busy = refuse("getItem");
    expect(applyRebind("thread.pin", "mod+shift+y")).toEqual({ ok: true });
    busy.mockRestore();
    expect(applyRebind("theme.toggle", "mod+alt+y")).toEqual({ ok: true });
    expect(stored("rein.keybindings")).toEqual({
      "approval.approve": "mod+shift+y",
      "theme.toggle": "mod+alt+y",
    });
    expect(commandRunBy("mod+shift+y")).toBe("approval.approve");
    expect(bindingFor("thread.pin")).not.toBe("mod+shift+y");
    // Settings says why the one chosen is not there.
    expect(chordTakenFrom("thread.pin")).toEqual({
      binding: "mod+shift+y",
      by: "approval.approve",
    });
    // Stored by two windows at one moment, it runs neither.
    otherTabWrites("rein.keybindings", {
      "approval.approve": "mod+shift+y",
      "thread.pin": "mod+shift+y",
    });
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.keybindings" }));
    expect(commandRunBy("mod+shift+y")).toBeNull();
  });

  it("gives a freed default back to its command, and never to Approve by a late write", () => {
    const pins = bindingFor("thread.pin");
    otherTabWrites("rein.keybindings", { "thread.pin": "mod+shift+u" });
    reloadKeybindings();
    const full = refuse("setItem");
    expect(applyRebind("approval.approve", pins)).toEqual({ ok: true });
    full.mockRestore();
    // Another window resets Pin before the choice here could be stored.
    otherTabWrites("rein.keybindings", {});
    expect(applyRebind("theme.toggle", "mod+alt+y")).toEqual({ ok: true });
    expect(stored("rein.keybindings")).toEqual({ "theme.toggle": "mod+alt+y" });
    expect(commandRunBy(pins)).toBe("thread.pin");
    expect(chordTakenFrom("approval.approve")).toEqual({ binding: pins, by: "thread.pin" });
  });

  it("keeps a chord given away here when its command is reset here, also stored late", () => {
    const pins = bindingFor("thread.pin");
    otherTabWrites("rein.keybindings", { "thread.pin": "mod+shift+u" });
    reloadKeybindings();
    const full = refuse("setItem");
    expect(applyRebind("approval.approve", pins)).toEqual({ ok: true });
    resetBinding("thread.pin");
    expect(commandRunBy(pins)).toBe("approval.approve");
    full.mockRestore();
    expect(applyRebind("theme.toggle", "mod+alt+y")).toEqual({ ok: true });
    expect(stored("rein.keybindings")).toEqual({
      "approval.approve": pins,
      "theme.toggle": "mod+alt+y",
    });
    expect(bindingFor("thread.pin")).toBe("");
  });

  it.each([
    ["Reset all", () => resetAllBindings(), {}],
    ["a reset", () => resetBinding("theme.toggle"), { "thread.pin": "mod+shift+u" }],
    [
      "a choice",
      () => void applyRebind("theme.toggle", "mod+alt+o"),
      { "thread.pin": "mod+shift+u" },
    ],
  ])("undoes no later choice of another window by %s that is stored late", (_what, act, left) => {
    otherTabWrites("rein.keybindings", {
      "theme.toggle": "mod+alt+y",
      "thread.pin": "mod+shift+u",
    });
    reloadKeybindings();
    const full = refuse("setItem");
    act();
    full.mockRestore();
    otherTabWrites("rein.keybindings", {
      "theme.toggle": "mod+alt+k",
      "thread.pin": "mod+shift+u",
    });
    window.dispatchEvent(new Event("pagehide"));
    expect(stored("rein.keybindings")).toEqual({ "theme.toggle": "mod+alt+k", ...left });
  });

  it("runs a refused change on what another tab stored since", () => {
    const setting = storedSetting({ key: "test.late", parse: numbers, onChange: () => undefined });
    const full = refuse("setItem");
    setting.update((latest) => ({ ...latest, a: (latest.a ?? 0) + 1 }));
    full.mockRestore();
    otherTabWrites("test.late", { a: 5, b: 2 });
    expect(setting.save((latest) => ({ ...latest, c: 3 }))).toBe(true);
    expect(stored("test.late")).toEqual({ a: 6, b: 2, c: 3 });
  });

  it("changes no key, also where access to the storage itself throws", () => {
    window.localStorage.setItem("test.key", "[1]");
    const change = vi.fn(() => "[2]");
    const blocked = vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
      throw new DOMException("denied", "SecurityError");
    });
    expect(readKey("test.key")).toBeUndefined();
    expect(changeKey("test.key", change)).toBe(false);
    blocked.mockRestore();
    const busy = refuse("getItem");
    expect(changeKey("test.key", change)).toBe(false);
    busy.mockRestore();
    expect(change).not.toHaveBeenCalled();
    expect(changeKey("test.key", change)).toBe(true);
    expect(readKey("test.key")).toBe("[2]");
    expect(changeKey("test.key", () => null)).toBe(true);
    expect(readKey("test.key")).toBeNull();
  });

  // One of each kind of place that changes a part of what a key holds.
  it.each<[string, string, unknown, () => void]>([
    [
      "a computer's colour",
      "rein.machines.colors",
      { a: "teal" },
      () => writeMachineColor("b", "rose"),
    ],
    ["closed groups", "rein.threadGroups.closed", ["g_1"], () => toggleGroup("g_2")],
    ["removed computers", "rein.machines.removed", ["m_1"], () => removeMachineHere("m_2")],
    [
      "starred models",
      "rein.modelFavorites.v1",
      [{ provider: "p", model: "a" }],
      () => toggleFavorite("p", "b"),
    ],
    [
      "computers that refuse",
      "rein.refused.computers",
      { "machine:a": { computer: "machine:a", since: 1, name: "a", host: null } },
      () => noteRefusal("machine:b", { name: "b", host: null }),
    ],
    [
      "computers known by their words",
      "rein.kept.computers",
      { "machine:a": { proofs: ["machine:a"], way: "machine:a", name: "a", hosts: [], at: 1 } },
      () => noteKeptComputer(["machine:b"], { way: "machine:b", name: "b", hosts: [] }),
    ],
  ])("loses no %s", (_what, key, held, change) => {
    otherTabWrites(key, held);
    const busy = refuse("getItem");
    change();
    busy.mockRestore();
    expect(stored(key)).toEqual(held);
  });
});

describe("a full store", () => {
  it("gives up the spare file copies kept with drafts before a setting", () => {
    const tray = "rein.attachments.v1.thread%3Ahost_a%1Fth_1";
    const blob = { id: "ab".repeat(32), name: "shot.png", mime: "image/png", size: 3 };
    window.localStorage.setItem(
      tray,
      JSON.stringify({
        updatedAt: 1,
        items: [{ name: "shot.png", mime: "image/png", size: 3, blob, data: "AQID" }],
      }),
    );
    // Storage refuses the setting while a spare copy takes the room.
    const setting = storedSetting({ key: "test.full", parse: numbers, onChange: () => undefined });
    const setItem = Storage.prototype.setItem;
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      const isFull = this.getItem(tray)?.includes('"data"');
      if (key === "test.full" && isFull) throw new DOMException("full", "QuotaExceededError");
      setItem.call(this, key, value);
    });
    setting.update((latest) => ({ ...latest, a: 1 }));
    full.mockRestore();
    expect(stored("test.full")).toEqual({ a: 1 });
    expect(stored(tray)).toEqual({
      updatedAt: 1,
      items: [{ name: "shot.png", mime: "image/png", size: 3, blob }],
    });
  });
});

describe("settings saved by several tabs", () => {
  it("keeps a shortcut another tab rebound, and refuses its chord here", () => {
    otherTabWrites("rein.keybindings", { "thread.new": "mod+shift+u" });
    expect(applyRebind("palette.toggle", "mod+shift+y")).toEqual({ ok: true });
    expect(stored("rein.keybindings")).toEqual({
      "thread.new": "mod+shift+u",
      "palette.toggle": "mod+shift+y",
    });
    expect(bindingFor("thread.new")).toBe("mod+shift+u");
    // The other tab's chord is taken, even before its storage event arrives.
    otherTabWrites("rein.keybindings", {
      "thread.new": "mod+shift+u",
      "palette.toggle": "mod+shift+y",
      "settings.open": "mod+shift+j",
    });
    expect(applyRebind("theme.toggle", "mod+shift+j")).toEqual({
      ok: false,
      code: "alreadyUsed",
      taken: "settings.open",
    });
  });

  it("keeps a notification switch another tab turned off", () => {
    otherTabWrites("rein.notifications", {
      approvals: false,
      finishedTurns: true,
      hostOffline: false,
    });
    setNotificationSetting("hostOffline", true);
    expect(stored("rein.notifications")).toEqual({
      approvals: false,
      finishedTurns: true,
      hostOffline: true,
    });
    expect(getNotificationSettings().approvals).toBe(false);
  });

  it("keeps the project sort another tab chose", () => {
    otherTabWrites("rein.sidebar.projects", {
      projectSort: "name",
      threadSort: "activity",
      order: [],
    });
    setThreadSort("name");
    expect(stored("rein.sidebar.projects")).toEqual({
      projectSort: "name",
      threadSort: "name",
      order: [],
    });
    expect(getProjectsState().prefs.projectSort).toBe("name");
    setProjectSort("activity");
  });

  it("keeps a thread's tool call mode another tab chose", () => {
    otherTabWrites(THREAD_TOOL_CALL_MODES_KEY, { thread_a: "zen" });
    setThreadToolCallMode("thread_b", "hide-all");
    expect(stored(THREAD_TOOL_CALL_MODES_KEY)).toEqual({ thread_a: "zen", thread_b: "hide-all" });
    expect(threadToolCallOverride("thread_a")).toBe("zen");
  });

  it("keeps a row item another tab hid", () => {
    otherTabWrites(THREAD_ROW_LAYOUT_KEY, {
      project: false,
      branch: true,
      pullRequest: true,
      provider: true,
    });
    setThreadRowItem("provider", false);
    expect(stored(THREAD_ROW_LAYOUT_KEY)).toEqual({
      project: false,
      branch: true,
      pullRequest: true,
      provider: false,
    });
  });

  it("hears a shortcut another tab rebound", () => {
    otherTabWrites("rein.keybindings", { "thread.new": "mod+shift+u" });
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.keybindings" }));
    expect(bindingFor("thread.new")).toBe("mod+shift+u");
  });
});
