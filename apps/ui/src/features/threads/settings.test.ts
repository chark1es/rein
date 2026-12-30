// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  getThreadSettings,
  reloadThreadSettings,
  setDefaultPermissionMode,
  THREAD_SETTINGS_DEFAULTS,
  toggleSection,
} from "@/features/threads/settings";

describe("thread settings", () => {
  beforeEach(() => window.localStorage.clear());

  it("starts on approval required", () => {
    expect(getThreadSettings().defaultPermissionMode).toBe(
      THREAD_SETTINGS_DEFAULTS.defaultPermissionMode,
    );
  });

  it("remembers the default permission mode on this device", () => {
    setDefaultPermissionMode("plan");
    expect(getThreadSettings().defaultPermissionMode).toBe("plan");
    expect(window.localStorage.getItem("rein.threads")).toContain('"plan"');
  });

  it("keeps another window's default when the sidebar changes just before reload", () => {
    setDefaultPermissionMode("approval_required");
    window.localStorage.setItem(
      "rein.threads",
      JSON.stringify({ defaultPermissionMode: "full_access" }),
    );
    toggleSection("working");
    reloadThreadSettings();
    expect(getThreadSettings().defaultPermissionMode).toBe("full_access");
    expect(getThreadSettings().openSections.working).toBe(true);
  });

  it("keeps the sections another window opened when a refused one is stored late", () => {
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("full");
    });
    const wasOpen = getThreadSettings().openSections.settled;
    toggleSection("settled");
    full.mockRestore();
    window.localStorage.setItem(
      "rein.threads",
      JSON.stringify({ openSections: { snoozed: true } }),
    );
    setDefaultPermissionMode("plan");
    expect(getThreadSettings().openSections).toMatchObject({ snoozed: true, settled: !wasOpen });
  });

  it("picks up a new default from another window", () => {
    setDefaultPermissionMode("approval_required");
    const key = "rein.threads";
    const newValue = JSON.stringify({ defaultPermissionMode: "full_access" });
    window.localStorage.setItem(key, newValue);
    window.dispatchEvent(
      new StorageEvent("storage", { key, newValue, storageArea: window.localStorage }),
    );
    expect(getThreadSettings().defaultPermissionMode).toBe("full_access");
  });
});
