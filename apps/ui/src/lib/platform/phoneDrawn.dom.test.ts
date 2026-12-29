// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it.each([
  { userAgent: "Android", maxTouchPoints: 5 },
  { userAgent: "Macintosh", maxTouchPoints: 5 },
])("waits for paint and tells the $userAgent touch shell just once", async (device) => {
  vi.resetModules();
  const { usePhoneDrawn } = await import("./phoneDrawn");
  vi.useFakeTimers();
  const invoke = vi.fn().mockRejectedValue(new Error("unknown command"));
  vi.stubGlobal("navigator", device);
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: vi.fn() });
  const { rerender } = renderHook((ready: boolean) => usePhoneDrawn(ready), {
    initialProps: false,
  });
  vi.advanceTimersByTime(100);
  expect(invoke).not.toHaveBeenCalled();
  rerender(true);
  vi.advanceTimersToNextFrame();
  expect(invoke).not.toHaveBeenCalled();
  rerender(false);
  vi.advanceTimersByTime(100);
  expect(invoke).not.toHaveBeenCalled();
  rerender(true);
  vi.advanceTimersByTime(100);
  rerender(false);
  rerender(true);
  vi.advanceTimersByTime(100);
  expect(invoke).toHaveBeenCalledExactlyOnceWith("ui_drawn");
});

it("uses the page's light and dark ground on both phones at launch", () => {
  const native = (name: string) =>
    readFileSync(resolve(__dirname, "../../../../mobile/native", name), "utf8");
  const boot = readFileSync(resolve(__dirname, "../../../public/theme-boot.js"), "utf8");
  const apple = JSON.parse(native("ios-launch/Launch.xcassets/ReinGround.colorset/Contents.json"));
  for (const [index, folder] of ["values", "values-night"].entries()) {
    const xml = native(`android/app/src/main/res/${folder}/themes.xml`);
    expect(xml).toContain('name="android:windowBackground">@color/rein_ground');
    const ground = xml.match(/name="rein_ground">(#[a-f0-9]{6})</)?.[1];
    expect(boot).toContain(`"${ground}"`);
    const { red, green, blue } = apple.colors[index].color.components;
    expect(`#${[red, green, blue].map((part) => part.slice(2)).join("")}`.toLowerCase()).toBe(
      ground,
    );
  }
  expect(native("android/app/src/main/java/dev/spwnd/rein/MainActivity.kt")).toContain(
    "webView.setBackgroundColor(getColor(R.color.rein_ground))",
  );
  expect(native("ios/Sources/ReinPush/ReinAppLife.swift")).toContain(
    'UIColor(named: "ReinGround")',
  );
});
