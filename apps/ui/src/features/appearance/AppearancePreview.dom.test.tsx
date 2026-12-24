// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { setMathRendering } from "@/lib/math/detect";
import { getState, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { setTerminalMatchesApp } from "@/lib/terminalTheme";
import { loadPalette, reloadAppearance, setTitlebarTint } from "@/lib/theme/appearance";
import { AppearancePreview } from "./AppearancePreview";

await ensureNamespaces(["settings", "sidebar"]);
beforeAll(async () => {
  await loadPalette();
});

afterEach(() => {
  cleanup();
  setMathRendering(true);
  setTerminalMatchesApp(true);
  window.localStorage.clear();
  reloadAppearance();
});

function show() {
  store.setState({
    ...getState(),
    focus: LOCAL_MACHINE,
    elsewhere: {},
    machines: {
      [LOCAL_MACHINE]: {
        key: LOCAL_MACHINE,
        name: "Studio",
        kind: "local",
        machineId: null,
        alwaysOn: null,
        color: "violet",
        colorSupported: true,
      },
    },
  });
  const { container } = render(<AppearancePreview />);
  return (selector: string) => container.querySelector(selector) as HTMLElement;
}

describe("the thread preview in Settings → Appearance", () => {
  it("is one picture with a name, of the computer in front", () => {
    const find = show();
    expect(screen.getByRole("img", { name: "Preview of an open thread in this theme" })).toBe(
      find(".q-ap"),
    );
    expect(find(".who").textContent).toBe("Studio");
  });

  it("shows formulas typeset, or as they were written", async () => {
    const find = show();
    await waitFor(() => expect(find(".formula .katex")).toBeTruthy(), { timeout: 3000 });
    act(() => setMathRendering(false));
    expect(find(".formula .katex")).toBeNull();
    expect(find(".formula").textContent).toBe("$p = 1 - (1 - q)^{20}$");
  });

  it("tints its title bar and pins its terminal dark as the switches say", async () => {
    const find = show();
    expect(find(".bar").classList.contains("tinted")).toBe(false);
    act(() => setTitlebarTint(true));
    expect(find(".bar").classList.contains("tinted")).toBe(true);
    document.documentElement.classList.add("light");
    await act(async () => setTerminalMatchesApp(false));
    expect(find(".term").style.background).toBe("rgb(15, 16, 18)");
    document.documentElement.classList.remove("light");
  });
});
