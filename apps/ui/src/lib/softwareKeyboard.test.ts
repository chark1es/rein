import { describe, expect, it } from "vitest";
import {
  isImeKey,
  isSoftwareKeyboardEnter,
  isSoftwareKeyboardOpen,
  isTouchPrimary,
} from "./softwareKeyboard";

function fakeWindow(options: {
  coarse: boolean;
  innerHeight?: number;
  viewport?: { height: number; scale: number } | null;
  virtualKeyboardHeight?: number;
}) {
  return {
    innerHeight: options.innerHeight ?? 800,
    matchMedia: ((query: string) => ({
      matches: query === "(pointer: coarse)" && options.coarse,
    })) as unknown as Window["matchMedia"],
    visualViewport: options.viewport ?? null,
    ...(options.virtualKeyboardHeight === undefined
      ? {}
      : {
          navigator: {
            virtualKeyboard: { boundingRect: { height: options.virtualKeyboardHeight } },
          } as unknown as Navigator,
        }),
  };
}

describe("software keyboard Enter (T3 Code's rule)", () => {
  it("asks only a device whose main pointer is a finger", () => {
    const desktop = fakeWindow({ coarse: false });
    expect(isTouchPrimary(desktop)).toBe(false);
    // A synthetic key with no code on a desktop still sends.
    expect(isSoftwareKeyboardEnter({ key: "Enter", code: "" }, desktop)).toBe(false);
  });

  it("treats a codeless Enter on a touch device as the on-screen keyboard's", () => {
    const phone = fakeWindow({ coarse: true });
    expect(isSoftwareKeyboardEnter({ key: "Enter", code: "" }, phone)).toBe(true);
    expect(isSoftwareKeyboardEnter({ key: "a", code: "" }, phone)).toBe(false);
  });

  it("lets a tablet's hardware Enter send while no on-screen keyboard is up", () => {
    const tablet = fakeWindow({ coarse: true, viewport: { height: 800, scale: 1 } });
    expect(isSoftwareKeyboardEnter({ key: "Enter", code: "Enter" }, tablet)).toBe(false);
  });

  it("sees the on-screen keyboard from the visual viewport or the VirtualKeyboard API", () => {
    const shrunk = fakeWindow({ coarse: true, viewport: { height: 450, scale: 1 } });
    expect(isSoftwareKeyboardOpen(shrunk)).toBe(true);
    expect(isSoftwareKeyboardEnter({ key: "Enter", code: "Enter" }, shrunk)).toBe(true);
    // Pinch-zoom shrinks the viewport's CSS height, not what it covers.
    const zoomed = fakeWindow({ coarse: true, viewport: { height: 400, scale: 2 } });
    expect(isSoftwareKeyboardOpen(zoomed)).toBe(false);
    const overlay = fakeWindow({ coarse: true, virtualKeyboardHeight: 320 });
    expect(isSoftwareKeyboardOpen(overlay)).toBe(true);
  });
});

describe("an IME's key", () => {
  it("is told by the composition or by WebKit's keyCode 229 after it ended", () => {
    expect(isImeKey({ isComposing: true, keyCode: 13 })).toBe(true);
    expect(isImeKey({ isComposing: false, keyCode: 229 })).toBe(true);
    expect(isImeKey({ isComposing: false, keyCode: 13 })).toBe(false);
  });

  it("is told from React's event too, which keeps the flag on the native one", () => {
    expect(isImeKey({ nativeEvent: { isComposing: true }, keyCode: 13 })).toBe(true);
    expect(isImeKey({ nativeEvent: { isComposing: false }, keyCode: 229 })).toBe(true);
    expect(isImeKey({ nativeEvent: { isComposing: false }, keyCode: 13 })).toBe(false);
  });
});
