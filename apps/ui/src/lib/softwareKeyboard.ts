/**
 * Whether an Enter came from an on-screen keyboard, the way T3 Code tells
 * (composer-logic.ts, softwareKeyboard.ts): an on-screen Enter inserts a
 * newline, since it has no Shift to ask for one, and Send is the button. A
 * hardware keyboard's Enter still sends, on a tablet too.
 *
 * Only a device whose main pointer is a finger is asked at all, so a desktop
 * (touch-screen laptops included: their main pointer is the mouse) keeps
 * Enter-to-send whatever a synthetic key event carries.
 */

/** How much of the window an on-screen keyboard covers at least. */
export const KEYBOARD_THRESHOLD = 150;

/** The VirtualKeyboard API (Chromium); absent elsewhere. */
type VirtualKeyboard = { readonly boundingRect: Pick<DOMRectReadOnly, "height"> };

type KeyboardWindow = Pick<Window, "innerHeight" | "matchMedia"> & {
  readonly visualViewport?: Pick<VisualViewport, "height" | "scale"> | null;
  readonly navigator?: Navigator & { readonly virtualKeyboard?: VirtualKeyboard };
  readonly document?: { readonly documentElement: Pick<Element, "hasAttribute"> };
};

function currentWindow(): KeyboardWindow | undefined {
  return typeof window === "undefined" ? undefined : window;
}

/** A phone or tablet: the main pointer is a finger, whatever the screen's width. */
export function isTouchPrimary(win: KeyboardWindow | undefined = currentWindow()): boolean {
  return typeof win?.matchMedia === "function" && win.matchMedia("(pointer: coarse)").matches;
}

/** Whether an on-screen keyboard covers part of the window right now. */
export function isSoftwareKeyboardOpen(win: KeyboardWindow | undefined = currentWindow()): boolean {
  if (!win) return false;
  // The Android app shrinks its window above the keyboard, so nothing below
  // differs there: `lib/platform/keyboardInset.ts` saw it open.
  if (win.document?.documentElement.hasAttribute("data-keyboard")) return true;
  const keyboard = win.navigator?.virtualKeyboard;
  if (keyboard && keyboard.boundingRect.height > 0) return true;
  const viewport = win.visualViewport;
  if (!viewport) return false;
  // iOS (and Chrome's default since 108) shrinks only the visual viewport.
  return win.innerHeight - viewport.height * viewport.scale > KEYBOARD_THRESHOLD;
}

/**
 * An Enter typed on an on-screen keyboard. Such a key has no physical key
 * behind it, so its `code` is empty; where a keyboard still reports one, the
 * keyboard covering the window gives it away.
 */
export function isSoftwareKeyboardEnter(
  event: { key: string; code: string },
  win: KeyboardWindow | undefined = currentWindow(),
): boolean {
  if (event.key !== "Enter" || !isTouchPrimary(win)) return false;
  return event.code === "" || isSoftwareKeyboardOpen(win);
}

/**
 * A key an IME is using, such as the Enter that confirms a Japanese or Chinese
 * conversion: it must never send, save or cancel. WebKit reports that Enter
 * after the composition ended, with `isComposing` false and `keyCode` 229.
 * Takes React's event or the browser's own.
 */
export function isImeKey(event: {
  keyCode: number;
  isComposing?: boolean;
  nativeEvent?: { isComposing: boolean };
}): boolean {
  return (event.nativeEvent ?? event).isComposing === true || event.keyCode === 229;
}
