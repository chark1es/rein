/**
 * A server browser profile's preferences as a file (ADR-280): the appearance,
 * language and time zone its pages see, and nothing else.
 *
 * The file never holds the profile's name, home page, sign-ins or whether
 * agents may use it, and a file with any other field is refused whole. A
 * refusal is a kind and never repeats what the file said, because a person
 * can pick the wrong file.
 */

import type { BrowserAppearance, ServerBrowserPrefs } from "@/gen";

export const PROFILE_FILE_FORMAT = "rein.server-browser-preferences";
export const PROFILE_FILE_VERSION = 1;
export const PROFILE_FILE_NAME = "rein-browser-preferences.json";

/** The largest file that is read, in bytes. An export is under 300. */
export const PROFILE_FILE_MAX_BYTES = 4 * 1024;

export const APPEARANCES: readonly BrowserAppearance[] = ["system", "light", "dark"];

/** What a file carries. Null is the computer's own language or time zone. */
export type FilePrefs = {
  appearance: BrowserAppearance;
  language: string | null;
  time_zone: string | null;
};

export type ProfileFileProblem =
  | "tooLarge"
  | "unreadable"
  | "notJson"
  | "notPreferences"
  | "newer"
  | "extra"
  | "missing"
  | "badAppearance"
  | "badLanguage"
  | "badTimeZone";

export type ProfileFileResult =
  | { ok: true; prefs: FilePrefs }
  | { ok: false; problem: ProfileFileProblem };

const FIELDS = ["format", "version", "appearance", "language", "time_zone"];

/** A language code as the daemon takes it, like `en-GB` or `de`. */
const LANGUAGE = /^[A-Za-z]{2,3}(?:-[A-Za-z0-9]{2,8})*$/;
const LANGUAGE_MAX = 35;

/** The shape of a time zone's name. The daemon knows which ones exist. */
const TIME_ZONE = /^[A-Za-z][A-Za-z0-9_+-]*(?:\/[A-Za-z0-9_+-]+)*$/;
const TIME_ZONE_MAX = 64;

const refuse = (problem: ProfileFileProblem): ProfileFileResult => ({ ok: false, problem });

/** The part of a profile's preferences a file carries. */
export function filePrefsOf(prefs: ServerBrowserPrefs): FilePrefs {
  return {
    appearance: prefs.appearance,
    language: prefs.language ?? null,
    time_zone: prefs.time_zone ?? null,
  };
}

export function sameFilePrefs(a: FilePrefs, b: FilePrefs): boolean {
  return a.appearance === b.appearance && a.language === b.language && a.time_zone === b.time_zone;
}

/** The text a profile's preferences export to. */
export function profileFileText(prefs: ServerBrowserPrefs): string {
  return `${JSON.stringify(
    { format: PROFILE_FILE_FORMAT, version: PROFILE_FILE_VERSION, ...filePrefsOf(prefs) },
    null,
    2,
  )}\n`;
}

/** Reads the text of an exported file. Every field must be there, and no other. */
export function parseProfileFile(text: string): ProfileFileResult {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return refuse("notJson");
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return refuse("notPreferences");
  const record = value as Record<string, unknown>;
  const { format, version, appearance, language, time_zone: timeZone } = record;
  if (format !== PROFILE_FILE_FORMAT) return refuse("notPreferences");
  if (typeof version === "number" && version > PROFILE_FILE_VERSION) return refuse("newer");
  if (version !== PROFILE_FILE_VERSION) return refuse("notPreferences");
  if (Object.keys(record).some((key) => !FIELDS.includes(key))) return refuse("extra");
  if (FIELDS.some((key) => !Object.hasOwn(record, key))) return refuse("missing");
  const scheme = APPEARANCES.find((known) => known === appearance);
  if (!scheme) return refuse("badAppearance");
  if (
    language !== null &&
    (typeof language !== "string" || language.length > LANGUAGE_MAX || !LANGUAGE.test(language))
  ) {
    return refuse("badLanguage");
  }
  if (
    timeZone !== null &&
    (typeof timeZone !== "string" || timeZone.length > TIME_ZONE_MAX || !TIME_ZONE.test(timeZone))
  ) {
    return refuse("badTimeZone");
  }
  return { ok: true, prefs: { appearance: scheme, language, time_zone: timeZone } };
}

/** Reads a file the person picked. One that is too large is never opened. */
export async function readProfileFile(file: File): Promise<ProfileFileResult> {
  if (file.size > PROFILE_FILE_MAX_BYTES) return refuse("tooLarge");
  let text: string;
  try {
    text = await file.text();
  } catch {
    return refuse("unreadable");
  }
  return parseProfileFile(text);
}

/**
 * Saves the export on this device through a temporary anchor. Its URL lives on
 * for a while, because WebKit can cancel a download whose URL is revoked in
 * the same tick (see `downloadTheme`).
 */
export function downloadProfileFile(prefs: ServerBrowserPrefs): void {
  const url = URL.createObjectURL(new Blob([profileFileText(prefs)], { type: "application/json" }));
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = PROFILE_FILE_NAME;
  anchor.rel = "noopener";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
