import { setBounded } from "@/lib/boundedMap";
import { threadKey } from "@/lib/store/pageOwner";

/**
 * How tall each embedded app last said it is, and at which width (ADR-295,
 * ADR-318). The thread unmounts a row that scrolls away, and an app says its
 * height only once it runs again: its place keeps this height from the first
 * frame, so the words around it do not move. In the startup bundle, unlike the
 * frame itself.
 */
type Said = { width: number; height: number };
/** The latest first, one per width. */
const heights = new Map<string, readonly Said[]>();
const HEIGHTS_MAX = 500;
/** The window's width, with a panel open and without, on two displays. */
const WIDTHS_MAX = 4;

/** The height of an app that has not said one, in px. */
export const APP_DEFAULT_HEIGHT = 320;

const keyOf = (threadId: string, toolCallId: string) => threadKey(threadId, toolCallId);

/** The height to lay an app's place out at before its width is known: the last it had. */
export function appHeight(threadId: string, toolCallId: string): number {
  return heights.get(keyOf(threadId, toolCallId))?.[0]?.height ?? APP_DEFAULT_HEIGHT;
}

/** The height it said at this width, or null: at another width it wraps differently. */
export function appHeightAt(threadId: string, toolCallId: string, width: number): number | null {
  const said = heights.get(keyOf(threadId, toolCallId));
  return said?.find((one) => one.width === width)?.height ?? null;
}

export function rememberAppHeight(
  threadId: string,
  toolCallId: string,
  height: number,
  width: number,
): void {
  const key = keyOf(threadId, toolCallId);
  const others = (heights.get(key) ?? []).filter((one) => one.width !== width);
  setBounded(heights, key, [{ width, height }, ...others].slice(0, WIDTHS_MAX), HEIGHTS_MAX);
}
