import { setBounded } from "@/lib/boundedMap";

/**
 * How tall each embedded app last said it is (ADR-295). The thread unmounts a
 * row that scrolls away, and an app says its height only once it runs again:
 * its place keeps this height from the first frame, so the words around it do
 * not move. In the startup bundle, unlike the frame itself.
 */
const heights = new Map<string, number>();
const HEIGHTS_MAX = 500;

/** The height of an app that has not said one, in px. */
export const APP_DEFAULT_HEIGHT = 320;

const keyOf = (threadId: string, toolCallId: string) => `${threadId}\u0000${toolCallId}`;

/** The height to lay an app's place out at. */
export function appHeight(threadId: string, toolCallId: string): number {
  return heights.get(keyOf(threadId, toolCallId)) ?? APP_DEFAULT_HEIGHT;
}

export function rememberAppHeight(threadId: string, toolCallId: string, height: number): void {
  setBounded(heights, keyOf(threadId, toolCallId), height, HEIGHTS_MAX);
}
