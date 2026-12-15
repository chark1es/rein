/**
 * The files a window capture adds to a draft (ADR-154): the picture, named
 * after its app and window, and, when the app's text was read, a text file
 * beside it that names the app and window and holds that text. Both are
 * what the agent reads, so the text file's few labels stay plain English,
 * like a pasted block's file name.
 */

import type { AppTextOutcome, CaptureResult } from "@/lib/platform/windowCapture";

/** Longest file name stem, in characters, before the extension. */
export const MAX_STEM_CHARS = 120;

/** Characters no file system takes in a name, and control characters. */
// biome-ignore lint/suspicious/noControlCharactersInRegex: control characters are what it removes
const UNSAFE = /[\\/:*?"<>|\u0000-\u001f\u007f​-‏‪-‮⁦-⁩﻿]/g;

function stamp(now: Date): string {
  const pad = (value: number) => value.toString().padStart(2, "0");
  return `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(
    now.getHours(),
  )}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
}

/**
 * The capture's file name stem: "App – Window title", made safe for every
 * file system, or `window-<time>` when the capture carries neither.
 */
export function captureStem(
  result: Pick<CaptureResult, "app_name" | "window_title">,
  now = new Date(),
): string {
  const app = result.app_name?.trim() ?? "";
  const title = result.window_title?.trim() ?? "";
  // The title often already names the app ("Inbox – Mail").
  const parts = title.includes(app) && title ? [title] : [app, title];
  const joined = parts
    .filter(Boolean)
    .join(" – ")
    .replace(UNSAFE, " ")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^\.+|\.+$/g, "")
    .trim();
  if (!joined) return `window-${stamp(now)}`;
  const chars = Array.from(joined);
  return chars.length > MAX_STEM_CHARS ? chars.slice(0, MAX_STEM_CHARS).join("").trim() : joined;
}

/** The text file's body: what it is, which window, then the text. */
export function appTextBody(
  result: Pick<CaptureResult, "app_name" | "window_title">,
  text: Extract<AppTextOutcome, { state: "included" }>,
): string {
  const lines = ["Text from a window capture (what the app exposes to accessibility tools)."];
  if (result.app_name) lines.push(`App: ${result.app_name}`);
  if (result.window_title) lines.push(`Window: ${result.window_title}`);
  if (text.truncated) lines.push("Cut short: the window had more text than a capture keeps.");
  if (text.timed_out) lines.push("Cut short: the app was too slow to read in full.");
  return `${lines.join("\n")}\n\n${text.text}\n`;
}

/** The files for one capture, picture first. */
export function captureFiles(
  result: CaptureResult,
  image: ArrayBuffer,
  now = new Date(),
): { image: File; text: File | null } {
  const stem = captureStem(result, now);
  const picture = new File([image], `${stem}.png`, { type: "image/png", lastModified: +now });
  const text =
    result.app_text.state === "included" && result.app_text.text.trim()
      ? new File([appTextBody(result, result.app_text)], `${stem}.txt`, {
          type: "text/plain",
          lastModified: +now,
        })
      : null;
  return { image: picture, text };
}
