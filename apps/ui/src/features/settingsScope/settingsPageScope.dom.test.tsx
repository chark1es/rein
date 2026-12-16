// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import { SETTINGS_SECTIONS } from "@/lib/settings";
import { emptySlice, getState, store } from "@/lib/store/appStore";

const { SCOPED_SECTIONS, SettingsPage } = await import("@/components/pages/SettingsPage");
const { getSettingsScope, setSettingsScope } = await import("./scope");

/** This device's own pages: they never show a computer picker (ADR-159). */
const DEVICE_ONLY = [
  "general",
  "appearance",
  "notifications",
  "chat",
  "voice",
  "capture",
  "shortcuts",
  "account",
  "labs",
  "hosts",
];

beforeAll(async () => {
  await ensureNamespaces([...PANE_NAMESPACES.settings, "settings", "common"]);
});

afterEach(cleanup);

/** atlas in front and orion behind it, both online. */
function twoComputers() {
  const before = getState();
  const orion = {
    ...emptySlice(),
    connection: { ...before.connection, status: "online" as const },
  };
  act(() =>
    store.setState({
      ...before,
      focus: "atlas",
      connection: { ...before.connection, status: "online" },
      elsewhere: { orion },
      machines: { atlas: { name: "atlas" }, orion: { name: "orion" } } as never,
    }),
  );
  return () => act(() => store.setState(before));
}

describe("which Settings pages take the computer picker", () => {
  it("classifies every page: this device's own, or backed by the computers", () => {
    for (const section of SETTINGS_SECTIONS) {
      const scoped = SCOPED_SECTIONS.has(section.key);
      expect(scoped || DEVICE_ONLY.includes(section.key), section.key).toBe(true);
      expect(scoped && DEVICE_ONLY.includes(section.key), section.key).toBe(false);
    }
  });

  it("shows no picker on a device-only page, even with two computers connected", () => {
    const restore = twoComputers();
    try {
      for (const section of ["general", "chat", "shortcuts"]) {
        render(<SettingsPage section={section} />);
        expect(document.querySelector(".q-scope-bar"), section).toBeNull();
        cleanup();
      }
    } finally {
      restore();
    }
  });

  it("shows the picker on a computer-backed page and resets it when Settings is left", () => {
    const restore = twoComputers();
    try {
      const { unmount } = render(<SettingsPage section="harnesses" />);
      expect(document.querySelector(".q-scope-bar")).not.toBeNull();
      expect(screen.getByRole("button", { name: /Settings for: All computers/ })).toBeTruthy();
      // A page each computer keeps for itself has one section per computer
      // (here only atlas has a client to read through).
      expect(screen.getByRole("region", { name: "atlas" })).toBeTruthy();
      act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
      unmount();
      expect(getSettingsScope()).toEqual({ kind: "all" });
    } finally {
      restore();
    }
  });
});
