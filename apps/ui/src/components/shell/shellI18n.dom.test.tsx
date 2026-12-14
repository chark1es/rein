// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { Sidebar } from "@/components/shell/Sidebar";
import { NewDeviceNotice } from "@/features/remote/DeviceApprovals";
import { i18n, LOCALES, setLocalePreference } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";

afterEach(async () => {
  cleanup();
  await act(() => setLocalePreference("en"));
});

describe("shell first paint with only startup namespaces loaded", () => {
  it("does not request the settings catalogue when NewDeviceNotice renders hidden at boot", () => {
    expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
    const { container } = render(<NewDeviceNotice />);
    expect(container.firstChild).toBeNull();
    expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
  });

  it("renders SettingsSidebar section labels on frame one in all four locales without loading settings", async () => {
    const initial = getState();
    store.setState({
      ...initial,
      ui: {
        ...initial.ui,
        route: { kind: "placeholder", surface: "settings", path: "/settings/general" },
      },
    });
    try {
      expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
      render(<Sidebar />);

      for (const [locale, expectedGeneral, expectedHosts] of [
        ["en", "General", "Hosts & devices"],
        ["es", "General", "Hosts y dispositivos"],
        ["ja", "一般", "ホストとデバイス"],
        ["zh-CN", "通用", "主机与设备"],
      ] as const) {
        await act(() => setLocalePreference(locale));
        expect(screen.getByRole("button", { name: expectedGeneral }), locale).toBeTruthy();
        expect(
          screen.getByRole("button", { name: new RegExp(expectedHosts) }),
          locale,
        ).toBeTruthy();
        expect(document.body.textContent, locale).not.toContain("settingsNav.sections");
        expect(document.body.textContent, locale).not.toContain("nav.sections");
      }

      // Every locale is covered and settings remained completely unloaded.
      expect(LOCALES).toHaveLength(4);
      expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
    } finally {
      store.setState(initial);
    }
  });
});
