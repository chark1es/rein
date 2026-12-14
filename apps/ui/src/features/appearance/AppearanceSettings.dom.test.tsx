// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { ensureNamespaces, i18n } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineInfo } from "@/lib/store/machines";
import { loadPalette, reloadAppearance, setCustomTheme } from "@/lib/theme/appearance";
import { type DerivedTheme, deriveTheme, startingCustomTheme } from "@/lib/theme/palette";
import { installPopupStubs } from "@/test/popups";
import { CustomThemeEditor, MachineColorsSection, unreadableWarning } from "./AppearanceSettings";

await ensureNamespaces(["settings"]);

beforeAll(async () => {
  installPopupStubs();
  await loadPalette();
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  reloadAppearance();
});

function connected(info: Partial<MachineInfo>) {
  store.setState({
    ...getState(),
    focus: LOCAL_MACHINE,
    elsewhere: {},
    machines: {
      [LOCAL_MACHINE]: {
        key: LOCAL_MACHINE,
        name: "Mac",
        kind: "local",
        machineId: null,
        alwaysOn: null,
        ...info,
      },
    },
  });
}

function radios(): HTMLElement[] {
  return screen.getAllByRole("radio");
}

describe("the computer colour picker (ADR-150)", () => {
  it("stays off, and says to update, for a computer on an older rein", () => {
    connected({ colorSupported: false });
    render(<MachineColorsSection />);
    expect(screen.getByText("Update rein on Mac to give it a color.")).toBeTruthy();
    for (const radio of radios()) expect(radio.getAttribute("aria-disabled")).toBe("true");
  });

  it("stays off until the computer has said it can keep a colour", () => {
    connected({});
    render(<MachineColorsSection />);
    expect(screen.getByText("Waiting for Mac to answer.")).toBeTruthy();
    for (const radio of radios()) expect(radio.getAttribute("aria-disabled")).toBe("true");
  });

  it("is on for a computer that can keep one", () => {
    connected({ colorSupported: true, color: "moss" });
    render(<MachineColorsSection />);
    expect(screen.getByText("Moss")).toBeTruthy();
    for (const radio of radios()) expect(radio.getAttribute("aria-disabled")).not.toBe("true");
  });
});

describe("the theme editor's warning (ADR-150)", () => {
  type SeedSet = { bg: string; side: string; fg: string; accent: string };
  // A light page beside a near-black sidebar: no grey reads on both.
  const SPLIT: SeedSet = { bg: "#ffffff", side: "#222222", fg: "#111111", accent: "#1f6fd1" };
  const GREY: SeedSet = { bg: "#666666", side: "#666666", fg: "#ffffff", accent: "#9fc5ff" };

  function edit(light: SeedSet, dark?: SeedSet) {
    store.setState({ ...getState(), ui: { ...getState().ui, theme: "light" } });
    const start = startingCustomTheme();
    setCustomTheme({ ...start, light, dark: dark ?? start.dark });
    render(<CustomThemeEditor />);
  }

  it("says when the colours leave some text unreadable, and in which mode", () => {
    edit(SPLIT);
    const warning = screen.getByText(/some text stays under 4\.5:1/);
    expect(warning.textContent).toMatch(/^In light mode,/);
  });

  it("says nothing when rein can keep it all readable", () => {
    edit(GREY);
    expect(screen.queryByText(/some text stays under 4\.5:1/)).toBeNull();
  });

  it("warns about dark mode while the light colours are on screen (council r2)", () => {
    edit(GREY, { bg: "#111111", side: "#eeeeee", fg: "#f4f4f4", accent: "#1f6fd1" });
    const warning = screen.getByText(/some text stays under 4\.5:1/);
    expect(warning.textContent).toMatch(/^In dark mode,/);
  });

  it("names both modes when both fall short", () => {
    edit(SPLIT, { bg: "#111111", side: "#eeeeee", fg: "#f4f4f4", accent: "#1f6fd1" });
    expect(screen.getByText(/some text stays under 4\.5:1/).textContent).toMatch(/^In both modes,/);
  });

  it("points at the page and sidebar, not the accent, when the accent is fine (council r2)", () => {
    edit(SPLIT);
    const warning = screen.getByText(/some text stays under 4\.5:1/).textContent ?? "";
    expect(warning).toContain("Bring the page and sidebar closer in lightness");
    expect(warning).not.toMatch(/accent/i);
  });

  it("names the accent only when a colour it decides falls short", () => {
    const t = i18n.getFixedT("en", ["settings", "common"] as const);
    const fine = deriveTheme(startingCustomTheme().light);
    const short = (tokens: DerivedTheme["unreadable"]) => ({ ...fine, unreadable: tokens });
    expect(unreadableWarning({ light: fine, dark: fine }, t)).toBeNull();
    expect(unreadableWarning({ light: short(["fg-3"]), dark: fine }, t)).not.toMatch(/accent/);
    expect(unreadableWarning({ light: fine, dark: short(["accent-tx"]) }, t)).toMatch(
      /^In dark mode,.*further from the text\. Another accent may help\.$/,
    );
  });
});
