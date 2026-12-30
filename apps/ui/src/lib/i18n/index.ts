import i18n, { type Resource, type ResourceLanguage } from "i18next";
import { useSyncExternalStore } from "react";
import { initReactI18next } from "react-i18next";

import enCommon from "./locales/en/common.json";
import enShell from "./locales/en/shell.json";
import enSidebar from "./locales/en/sidebar.json";
import enThreadShell from "./locales/en/threadShell.json";

/**
 * UI translations.
 *
 * English is the source language, so a missing key in any other language falls
 * back to the English text, never to the raw key. Only the four startup
 * namespaces (`common`, `shell`, `sidebar`, `threadShell`) ship in the startup
 * bundle; every other English namespace and every non-English catalogue loads
 * on demand when its screen opens or when the person picks that language.
 *
 * See docs/i18n.md for how to add a string, an area or a language.
 */

export const LOCALES = ["en", "zh-CN", "es", "ja"] as const;
export type Locale = (typeof LOCALES)[number];
export type LocalePreference = "system" | Locale;

/** Every namespace, one per UI area plus `common` for shared words. */
export const NAMESPACES = [
  "browser",
  "common",
  "commands",
  "composer",
  "devices",
  "dialogs",
  "ide",
  "instructions",
  "issues",
  "library",
  "mcpApps",
  "memory",
  "navigation",
  "pairing",
  "preview",
  "pullRequests",
  "secrets",
  "settings",
  "shell",
  "sidebar",
  "ssh",
  "sync",
  "thread",
  "threadShell",
  "usage",
  "welcome",
  "workflows",
] as const;
export type Namespace = (typeof NAMESPACES)[number];

/**
 * Namespaces bundled at startup for first paint. `threadShell` is what is said
 * about a thread without its view: states, refusals, approvals, the frame of a
 * thread on its way. The rest of the view's texts are in `thread` and load with it.
 */
export const STARTUP_NAMESPACES = ["common", "shell", "sidebar", "threadShell"] as const;
export type StartupNamespace = (typeof STARTUP_NAMESPACES)[number];

export const DEFAULT_LOCALE: Locale = "en";

/** Each language in its own name, for the Language picker. */
export const LOCALE_NAMES: Record<Locale, string> = {
  en: "English",
  "zh-CN": "简体中文",
  es: "Español",
  ja: "日本語",
};

/**
 * English for every namespace except `mcpApps`, whose English loads with the
 * MCP App frame's own chunk (ADR-149) so the startup bundle does not carry it.
 */
export const englishResources = {
  common: enCommon,
  shell: enShell,
  sidebar: enSidebar,
  threadShell: enThreadShell,
} as const;

const STORAGE_KEY = "rein.locale";

/**
 * Lazily loaded catalogues for every non-startup English namespace and every
 * other language. Vite turns each JSON file into its own chunk, so first paint
 * only downloads the four startup namespaces for the active language.
 */
const catalogueLoaders = import.meta.glob<{ default: ResourceLanguage[string] }>([
  "./locales/*/*.json",
  "!./locales/en/common.json",
  "!./locales/en/shell.json",
  "!./locales/en/sidebar.json",
  "!./locales/en/threadShell.json",
]);

/**
 * The supported language for a BCP 47 tag, or null when rein has none.
 *
 * Chinese maps to Simplified Chinese only for Simplified tags (`zh`, `zh-CN`,
 * `zh-SG`, `zh-Hans…`); a Traditional reader (`zh-TW`, `zh-HK`, `zh-Hant…`)
 * gets the next language they prefer, or English, rather than a script they
 * did not ask for.
 */
export function matchLocale(tag: string): Locale | null {
  const lower = tag.trim().toLowerCase().replace(/_/g, "-");
  if (!lower) return null;
  const [language, ...rest] = lower.split("-");
  switch (language) {
    case "en":
      return "en";
    case "es":
      return "es";
    case "ja":
      return "ja";
    case "zh": {
      if (rest.includes("hant")) return null;
      if (rest.includes("hans")) return "zh-CN";
      const region = rest.find((part) => part.length === 2);
      if (region === "tw" || region === "hk" || region === "mo") return null;
      return "zh-CN";
    }
    default:
      return null;
  }
}

/** The first of the system's preferred languages rein supports, else English. */
export function systemLocale(
  languages: readonly string[] | undefined = typeof navigator === "undefined"
    ? undefined
    : navigator.languages?.length
      ? navigator.languages
      : [navigator.language],
): Locale {
  for (const tag of languages ?? []) {
    const match = typeof tag === "string" ? matchLocale(tag) : null;
    if (match) return match;
  }
  return DEFAULT_LOCALE;
}

function isPreference(value: unknown): value is LocalePreference {
  return value === "system" || (LOCALES as readonly unknown[]).includes(value);
}

function readPreference(): LocalePreference {
  try {
    const stored = window.localStorage.getItem(STORAGE_KEY);
    if (isPreference(stored)) return stored;
  } catch {
    // localStorage may be unavailable in a locked-down webview.
  }
  return "system";
}

let preference: LocalePreference = "system";
const listeners = new Set<() => void>();

export function resolveLocale(pref: LocalePreference): Locale {
  return pref === "system" ? systemLocale() : pref;
}

/** Namespaces the app has needed so far; a language switch reloads all of them. */
const requestedNamespaces = new Set<Namespace>(STARTUP_NAMESPACES);
const loadedBundles = new Set<string>(
  STARTUP_NAMESPACES.map((namespace) => `${DEFAULT_LOCALE}/${namespace}`),
);
const inFlightBundles = new Map<string, Promise<void>>();

function loadBundle(locale: Locale, namespace: Namespace): Promise<void> {
  const key = `${locale}/${namespace}`;
  if (loadedBundles.has(key)) return Promise.resolve();
  const existing = inFlightBundles.get(key);
  if (existing) return existing;
  const loader = catalogueLoaders[`./locales/${locale}/${namespace}.json`];
  if (!loader) {
    loadedBundles.add(key);
    return Promise.resolve();
  }
  const promise = loader()
    .then((module) => {
      i18n.addResourceBundle(locale, namespace, module.default, true, false);
      loadedBundles.add(key);
    })
    .finally(() => {
      inFlightBundles.delete(key);
    });
  inFlightBundles.set(key, promise);
  return promise;
}

/**
 * Loads `namespaces` for English (the fallback) and the active language so a
 * lazily loaded screen renders with its translations ready on frame one.
 */
export async function ensureNamespaces(namespaces: readonly Namespace[]): Promise<void> {
  if (namespaces.length === 0) return;
  const locale = activeLocale();
  const tasks: Promise<void>[] = [];
  for (const namespace of namespaces) {
    requestedNamespaces.add(namespace);
    tasks.push(loadBundle(DEFAULT_LOCALE, namespace));
    if (locale !== DEFAULT_LOCALE) tasks.push(loadBundle(locale, namespace));
  }
  await Promise.all(tasks);
}

/**
 * Loads `namespace` before formatting `key`, for async startup paths that
 * format a string from a non-startup catalogue on error.
 */
export async function translateNamespace(
  namespace: Namespace,
  key: string,
  options?: Record<string, unknown>,
): Promise<string> {
  await ensureNamespaces([namespace]);
  return String(i18n.t(`${namespace}:${key}` as never, options as never));
}

async function loadCatalogues(locale: Locale): Promise<void> {
  await Promise.all([...requestedNamespaces].map((namespace) => loadBundle(locale, namespace)));
}

/**
 * Safety net for components that call `useTranslation("settings")` outside a
 * lazy-pane loader: i18next asks this backend for any namespace not yet in
 * memory and re-renders once its JSON chunk arrives.
 */
const lazyBackend = {
  type: "backend" as const,
  init() {},
  read(
    language: string,
    namespace: string,
    callback: (error: unknown, data: ResourceLanguage[string] | false) => void,
  ) {
    if (!(LOCALES as readonly string[]).includes(language)) {
      callback(null, false);
      return;
    }
    const loader = catalogueLoaders[`./locales/${language}/${namespace}.json`];
    if (!loader) {
      callback(null, false);
      return;
    }
    if ((NAMESPACES as readonly string[]).includes(namespace)) {
      requestedNamespaces.add(namespace as Namespace);
    }
    void loader().then(
      (module) => {
        loadedBundles.add(`${language}/${namespace}`);
        callback(null, module.default);
      },
      (error) => callback(error, false),
    );
  },
};

function setDocumentLanguage(locale: string): void {
  if (typeof document === "undefined") return;
  document.documentElement.lang = locale;
}

let switchToken = 0;

/**
 * Load a language's catalogues and switch every mounted component to it.
 *
 * A failed load (an offline webview missing a chunk) keeps the current
 * language rather than showing keys; the next switch tries again.
 */
async function applyLocale(locale: Locale): Promise<void> {
  const token = ++switchToken;
  try {
    await loadCatalogues(locale);
  } catch {
    return;
  }
  // A later choice won the race; do not undo it.
  if (token !== switchToken) return;
  await i18n.changeLanguage(locale);
}

i18n
  .use(lazyBackend)
  .use(initReactI18next)
  .init({
    lng: DEFAULT_LOCALE,
    fallbackLng: DEFAULT_LOCALE,
    supportedLngs: [...LOCALES],
    // Keep `zh-CN` as one code; i18next would otherwise also look for `zh`.
    load: "currentOnly",
    ns: [...STARTUP_NAMESPACES],
    defaultNS: "common",
    resources: { en: { ...englishResources } } as unknown as Resource,
    partialBundledLanguages: true,
    // Startup English is bundled, so the first render never waits.
    initAsync: false,
    react: {
      // Lazy namespaces never suspend components outside a pane boundary.
      useSuspense: false,
    },
    interpolation: {
      // React escapes text already.
      escapeValue: false,
    },
    returnNull: false,
    // An empty value is deliberate (no second line, no space between Chinese
    // or Japanese sentences), so it is returned as is, not replaced by English.
    // The catalogue test allows "" only where English is empty too or the key
    // is a sentence separator.
    returnEmptyString: true,
  });

i18n.on("languageChanged", (lng) => {
  setDocumentLanguage(lng);
  for (const listener of listeners) listener();
});

/**
 * Read the saved choice and switch to it before the first render, so a
 * non-English reader does not see an English flash. Never rejects.
 */
export async function prepareI18n(): Promise<void> {
  preference = readPreference();
  setDocumentLanguage(i18n.language);
  if (typeof window !== "undefined") {
    window.addEventListener("languagechange", () => {
      if (preference === "system") void applyLocale(systemLocale());
    });
  }
  await applyLocale(resolveLocale(preference));
}

export function localePreference(): LocalePreference {
  return preference;
}

/** Save the person's choice and apply it at once. */
export async function setLocalePreference(next: LocalePreference): Promise<void> {
  preference = next;
  try {
    window.localStorage.setItem(STORAGE_KEY, next);
  } catch {
    // Non-fatal: the choice still applies for this session.
  }
  for (const listener of listeners) listener();
  await applyLocale(resolveLocale(next));
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useLocalePreference(): LocalePreference {
  return useSyncExternalStore(subscribe, localePreference, () => "system");
}

/** The language the UI shows now. */
export function activeLocale(): Locale {
  const current = i18n.resolvedLanguage ?? i18n.language;
  return (LOCALES as readonly string[]).includes(current) ? (current as Locale) : DEFAULT_LOCALE;
}

export function useActiveLocale(): Locale {
  return useSyncExternalStore(subscribe, activeLocale, () => DEFAULT_LOCALE);
}

// Formatting. Dates, times and numbers go through Intl with the active
// language, never through string building.

/**
 * Number formatters by language and options. Lists and diffs format a figure
 * per row, and building an `Intl.NumberFormat` is far slower than using one.
 * The language is part of the key, so a language switch gets a new formatter.
 */
const numberFormats = new Map<string, Intl.NumberFormat>();

function numberFormat(locale: Locale, options?: Intl.NumberFormatOptions): Intl.NumberFormat {
  const key = `${locale}\u0000${JSON.stringify(options ?? {})}`;
  let format = numberFormats.get(key);
  if (!format) {
    format = new Intl.NumberFormat(locale, options);
    numberFormats.set(key, format);
  }
  return format;
}

export function formatNumber(value: number, options?: Intl.NumberFormatOptions): string {
  return numberFormat(activeLocale(), options).format(value);
}

/** How long the device's time zone is taken as read; reading it builds a formatter. */
const ZONE_FOR_MS = 60_000;
let zone = { name: "", offset: 0, readAt: Number.NEGATIVE_INFINITY };

/** The device's time zone now: it can change while the app is open. */
function deviceZone(): string {
  const now = Date.now();
  const offset = new Date(now).getTimezoneOffset();
  const age = now - zone.readAt;
  if (age < 0 || age > ZONE_FOR_MS || offset !== zone.offset) {
    zone = { name: new Intl.DateTimeFormat().resolvedOptions().timeZone, offset, readAt: now };
  }
  return zone.name;
}

/**
 * Date formatters by language, time zone and options, for the same reason as
 * {@link numberFormats}. A formatter keeps the zone it was built in, so the
 * device's own is in the key: after a flight, times read in the new one.
 */
const dateFormats = new Map<string, Intl.DateTimeFormat>();

function dateFormat(locale: Locale, options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = `${locale}\u0000${deviceZone()}\u0000${JSON.stringify(options)}`;
  let format = dateFormats.get(key);
  if (!format) {
    format = new Intl.DateTimeFormat(locale, options);
    dateFormats.set(key, format);
  }
  return format;
}

const relativeFormats = new Map<string, Intl.RelativeTimeFormat>();

function relativeFormat(
  locale: Locale,
  options: Intl.RelativeTimeFormatOptions,
): Intl.RelativeTimeFormat {
  const key = `${locale}\u0000${JSON.stringify(options)}`;
  let format = relativeFormats.get(key);
  if (!format) {
    format = new Intl.RelativeTimeFormat(locale, options);
    relativeFormats.set(key, format);
  }
  return format;
}

export function formatDateTime(
  value: Date | number | string,
  options: Intl.DateTimeFormatOptions = { dateStyle: "medium", timeStyle: "short" },
): string {
  const date = value instanceof Date ? value : new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return dateFormat(activeLocale(), options).format(date);
}

const RELATIVE_STEPS: Array<[Intl.RelativeTimeFormatUnit, number]> = [
  ["second", 60],
  ["minute", 60],
  ["hour", 24],
  ["day", 7],
  ["week", 4.34524],
  ["month", 12],
  ["year", Number.POSITIVE_INFINITY],
];

/** "3 minutes ago" / "in 2 hours", in the active language. */
export function formatRelativeTime(
  value: Date | number | string,
  now: number = Date.now(),
  options: Intl.RelativeTimeFormatOptions = { numeric: "auto" },
): string {
  const time = value instanceof Date ? value.getTime() : new Date(value).getTime();
  if (Number.isNaN(time)) return "";
  let delta = (time - now) / 1000;
  const format = relativeFormat(activeLocale(), options);
  for (const [unit, size] of RELATIVE_STEPS) {
    if (Math.abs(delta) < size) return format.format(Math.round(delta), unit);
    delta /= size;
  }
  return format.format(Math.round(delta), "year");
}

const AGE_STEPS: Array<[number, "minute" | "hour" | "day"]> = [
  [86_400_000, "day"],
  [3_600_000, "hour"],
  [60_000, "minute"],
];

/**
 * How long ago (or how far ahead) a moment is, as one compact unit for a
 * narrow column: "now", "5m", "3h", "2d" in English, "5分钟" in Chinese.
 * The caller words the direction ("wakes in {{age}}"). An unknown time is "—".
 */
export function formatAge(value: Date | number | string, now: number = Date.now()): string {
  const time =
    value instanceof Date ? value.getTime() : typeof value === "number" ? value : Date.parse(value);
  if (!Number.isFinite(time)) return "—";
  const delta = Math.abs(now - time);
  for (const [size, unit] of AGE_STEPS) {
    if (delta >= size) {
      return formatNumber(Math.floor(delta / size), {
        style: "unit",
        unit,
        unitDisplay: "narrow",
      });
    }
  }
  return relativeFormat(activeLocale(), { numeric: "auto" }).format(0, "second");
}

/**
 * A length of time as hours, minutes and seconds in the active language
 * ("2 hr 30 min" / "2小时30分钟"). The largest two non-zero units are shown.
 */
export function formatDuration(ms: number): string {
  const total = Number.isFinite(ms) && ms > 0 ? Math.round(ms / 1000) : 0;
  const parts: Array<[number, "hour" | "minute" | "second"]> = [
    [Math.floor(total / 3600), "hour"],
    [Math.floor((total % 3600) / 60), "minute"],
    [total % 60, "second"],
  ];
  const shown = parts.filter(([amount]) => amount > 0).slice(0, 2);
  const picked = shown.length ? shown : [[0, "second"] as const];
  // Intl's short units put a space before each Japanese unit and none after
  // it ("6 時間30 分"); Japanese takes its unit words from CLOCK_UNITS instead.
  if (activeLocale() === "ja") {
    return picked.map(([amount, unit]) => formatClockUnit(amount, unit)).join("");
  }
  const units = picked.map(([amount, unit]) =>
    formatNumber(amount, { style: "unit", unit, unitDisplay: "short" }),
  );
  return new Intl.ListFormat(activeLocale(), { style: "narrow", type: "unit" }).format(units);
}

export type ClockUnit = "millisecond" | "second" | "minute" | "hour" | "day";

/**
 * How Chinese and Japanese write a clock figure's units: the unit word sits
 * right after the number, with no space on either side ("2分05秒",
 * "1時間30分"). Intl's narrow units fall back to Latin letters in Japanese
 * ("2m05s") and its short units add a space before each unit ("2 分05 秒"),
 * so these languages take their units from here. Every other language uses
 * Intl's narrow units ("2m 05s", "2min 05s"). A setting in code, not in the
 * catalogue, so a translated value can never change how the code reads it.
 */
const CLOCK_UNITS: Partial<Record<Locale, Record<ClockUnit, string>>> = {
  "zh-CN": { millisecond: "毫秒", second: "秒", minute: "分", hour: "小时", day: "天" },
  ja: { millisecond: "ミリ秒", second: "秒", minute: "分", hour: "時間", day: "日" },
};

/**
 * One amount of a clock unit in the active language: "450ms", "1.7s" in
 * English, "450毫秒" in Chinese, "1.7秒" in Japanese.
 */
export function formatClockUnit(
  value: number,
  unit: ClockUnit,
  options: Intl.NumberFormatOptions = {},
): string {
  const words = CLOCK_UNITS[activeLocale()];
  if (words) return `${formatNumber(value, options)}${words[unit]}`;
  return formatNumber(value, { ...options, style: "unit", unit, unitDisplay: "narrow" });
}

/**
 * A length of time for a ticking figure or a table cell, as at most two units
 * with the second padded so the width holds: "9s", "2m 05s", "1h 30m" in
 * English, "2分05秒" and "1小时30分" in Chinese, "1時間30分" in Japanese.
 */
export function formatClock(seconds: number): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.round(seconds) : 0;
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const rest = total % 60;
  const pad = { minimumIntegerDigits: 2 };
  const pair = (major: string, minor: string) =>
    CLOCK_UNITS[activeLocale()] ? `${major}${minor}` : formatList([major, minor], "unit", "narrow");
  if (hours > 0) {
    return pair(formatClockUnit(hours, "hour"), formatClockUnit(minutes, "minute", pad));
  }
  if (minutes > 0) {
    return pair(formatClockUnit(minutes, "minute"), formatClockUnit(rest, "second", pad));
  }
  return formatClockUnit(rest, "second");
}

/**
 * How long until a far-off moment, coarse enough for a clock that ticks every
 * half minute: whole minutes under an hour ("14m"), hours and minutes under a
 * day ("2h 14m"), then days and hours ("4d 6h", "4天6小时", "4日6時間").
 */
export function formatCountdown(seconds: number): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.ceil(seconds) : 0;
  if (total < 3600) return formatClockUnit(Math.max(1, Math.ceil(total / 60)), "minute");
  if (total < 86_400) return formatClock(total);
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3600);
  const major = formatClockUnit(days, "day");
  if (hours === 0) return major;
  const minor = formatClockUnit(hours, "hour");
  return CLOCK_UNITS[activeLocale()]
    ? `${major}${minor}`
    : formatList([major, minor], "unit", "narrow");
}

/**
 * A list joined the way the active language joins one ("a, b and c").
 * `narrow` suits a table cell of names: "a, b, c" in English, "a、b、c" in
 * Chinese and Japanese.
 */
export function formatList(
  items: readonly string[],
  type: Intl.ListFormatType = "conjunction",
  style: Intl.ListFormatStyle = "long",
) {
  return new Intl.ListFormat(activeLocale(), { style, type }).format(items);
}

export { i18n };

/**
 * Adds English for a namespace that loads with its feature's chunk rather
 * than at startup (see `englishResources`).
 */
export function addEnglishCatalogue(namespace: Namespace, bundle: ResourceLanguage[string]): void {
  if (!i18n.hasResourceBundle(DEFAULT_LOCALE, namespace)) {
    i18n.addResourceBundle(DEFAULT_LOCALE, namespace, bundle, true, true);
  }
}
