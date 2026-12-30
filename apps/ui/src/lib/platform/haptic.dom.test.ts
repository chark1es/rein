// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { haptic } from "./haptic";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("does nothing in a phone browser or a desktop app", () => {
  vi.stubGlobal("navigator", { userAgent: "Android" });
  expect(() => haptic("impact")).not.toThrow();
  vi.stubGlobal("navigator", { userAgent: "Linux" });
  const invoke = vi.fn();
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: vi.fn() });
  haptic("impact");
  expect(invoke).not.toHaveBeenCalled();
});

it("lets an older phone shell decline feedback without interrupting the action", () => {
  const invoke = vi.fn().mockRejectedValue(new Error("unknown command"));
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: vi.fn() });
  vi.stubGlobal("navigator", { userAgent: "Android" });
  haptic("success");
  expect(invoke).toHaveBeenCalledExactlyOnceWith("haptic", { kind: "success" });
});
