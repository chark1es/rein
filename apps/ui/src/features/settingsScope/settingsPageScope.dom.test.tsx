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

  it("explains a lone computer that is offline instead of showing a bare page", () => {
    const before = getState();
    act(() =>
      store.setState({
        ...before,
        focus: "atlas",
        connection: { ...before.connection, status: "offline" },
        elsewhere: {},
        machines: { atlas: { name: "atlas" } } as never,
      }),
    );
    try {
      render(<SettingsPage section="harnesses" />);
      // No picker with one computer, but the line saying why nothing is here.
      expect(screen.queryByRole("button", { name: /Settings for:/ })).toBeNull();
      expect(document.querySelector(".q-scope-note")?.textContent).toContain(
        "atlas is not connected",
      );
    } finally {
      act(() => store.setState(before));
    }
  });

  it("keeps naming a computer that goes away under All computers", () => {
    const restore = twoComputers();
    try {
      render(<SettingsPage section="harnesses" />);
      expect(document.querySelector(".q-scope-note")).toBeNull();
      // orion is switched off on Hosts: it leaves the connected computers.
      act(() => store.setState({ ...getState(), elsewhere: {} }));
      expect(document.querySelector(".q-scope-note")?.textContent).toContain(
        "orion is not connected",
      );
      cleanup();
      // A new visit starts from the computers connected then.
      render(<SettingsPage section="harnesses" />);
      expect(document.querySelector(".q-scope-note")).toBeNull();
    } finally {
      restore();
    }
  });

  it("shows the picker on the phone's Settings list, and a pick holds for the page it opens", () => {
    const restore = twoComputers();
    const matchMedia = window.matchMedia;
    window.matchMedia = ((query: string) => ({
      matches: query === "(max-width: 639px)",
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    })) as unknown as typeof window.matchMedia;
    try {
      const { rerender } = render(<SettingsPage />);
      expect(screen.getByRole("heading", { level: 1, name: "Settings" })).toBeTruthy();
      expect(screen.getByRole("button", { name: /Settings for: All computers/ })).toBeTruthy();
      act(() => setSettingsScope({ kind: "computer", key: "orion", name: "orion" }));
      expect(screen.getByRole("button", { name: /Settings for: orion/ })).toBeTruthy();
      // Opening a page from the list keeps the Settings visit, and its pick.
      rerender(<SettingsPage section="harnesses" />);
      expect(getSettingsScope()).toEqual({ kind: "computer", key: "orion", name: "orion" });
      expect(screen.getByRole("button", { name: /Settings for: orion/ })).toBeTruthy();
    } finally {
      window.matchMedia = matchMedia;
      restore();
    }
  });
});
