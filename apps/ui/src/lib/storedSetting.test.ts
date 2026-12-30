// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  getNotificationSettings,
  reloadNotificationSettings,
  setNotificationSetting,
} from "@/features/notifications/settings";
import { getProjectsState, setProjectSort, setThreadSort } from "@/features/projects/store";
import { applyRebind, bindingFor, reloadKeybindings } from "@/lib/keybindings";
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

beforeEach(() => {
  window.localStorage.clear();
  reloadKeybindings();
  reloadNotificationSettings();
  reloadThreadRowLayout();
  reloadToolCallModes();
});

afterEach(() => {
  window.localStorage.clear();
});

describe("storedSetting", () => {
  function counter(key: string) {
    let changes = 0;
    const setting = storedSetting<Record<string, number>>({
      key,
      read: () => (stored(key) as Record<string, number> | null) ?? {},
      write: (value) => window.localStorage.setItem(key, JSON.stringify(value)),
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
    let refuse = true;
    const setting = storedSetting<Record<string, number>>({
      key: "test.refused",
      read: () => (stored("test.refused") as Record<string, number> | null) ?? {},
      write: (value) => {
        if (refuse) throw new Error("quota");
        window.localStorage.setItem("test.refused", JSON.stringify(value));
      },
      onChange: () => undefined,
    });
    setting.update((latest) => ({ ...latest, a: 1 }));
    expect(setting.get()).toEqual({ a: 1 });
    refuse = false;
    setting.update((latest) => ({ ...latest, b: 2 }));
    expect(stored("test.refused")).toEqual({ a: 1, b: 2 });
  });

  it("saves all or nothing: a refused change is not made", () => {
    let refuse = false;
    const setting = storedSetting<Record<string, number>>({
      key: "test.saved",
      read: () => (stored("test.saved") as Record<string, number> | null) ?? {},
      write: (value) => {
        if (refuse) throw new Error("quota");
        window.localStorage.setItem("test.saved", JSON.stringify(value));
      },
      onChange: () => undefined,
    });
    expect(setting.save((latest) => ({ ...latest, a: 1 }))).toBe(true);
    refuse = true;
    expect(setting.save((latest) => ({ ...latest, b: 2 }))).toBe(false);
    expect(setting.get()).toEqual({ a: 1 });
    expect(setting.isStored()).toBe(true);
    // What was taken for the session goes along with the next save that works.
    setting.update((latest) => ({ ...latest, c: 3 }));
    expect(setting.isStored()).toBe(false);
    refuse = false;
    expect(setting.save((latest) => ({ ...latest, b: 2 }))).toBe(true);
    expect(stored("test.saved")).toEqual({ a: 1, b: 2, c: 3 });
    expect(setting.isStored()).toBe(true);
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
    const setting = storedSetting<Record<string, number>>({
      key: "test.full",
      read: () => (stored("test.full") as Record<string, number> | null) ?? {},
      write: (value) => {
        if (window.localStorage.getItem(tray)?.includes('"data"')) throw new Error("quota");
        window.localStorage.setItem("test.full", JSON.stringify(value));
      },
      onChange: () => undefined,
    });
    setting.update((latest) => ({ ...latest, a: 1 }));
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
