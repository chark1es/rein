// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { getState, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineInfo } from "@/lib/store/machines";
import { loadPalette, reloadAppearance, setCustomTheme } from "@/lib/theme/appearance";
import { startingCustomTheme } from "@/lib/theme/palette";
import { installPopupStubs } from "@/test/popups";
import { CustomThemeEditor, MachineColorsSection } from "./AppearanceSettings";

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
  function edit(light: { bg: string; side: string; fg: string; accent: string }) {
    store.setState({ ...getState(), ui: { ...getState().ui, theme: "light" } });
    setCustomTheme({ ...startingCustomTheme(), light });
    render(<CustomThemeEditor />);
  }

  it("says when the colours leave some text unreadable", () => {
    edit({ bg: "#ffffff", side: "#222222", fg: "#111111", accent: "#1f6fd1" });
    expect(screen.getByText(/Some text can’t reach 4\.5:1 on these colors/)).toBeTruthy();
  });

  it("says nothing when rein can keep it all readable", () => {
    edit({ bg: "#666666", side: "#666666", fg: "#ffffff", accent: "#9fc5ff" });
    expect(screen.queryByText(/Some text can’t reach 4\.5:1/)).toBeNull();
  });
});
