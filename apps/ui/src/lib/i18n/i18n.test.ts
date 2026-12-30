// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { formatClock, formatClockUnit, formatDuration, formatRelativeTime } from "./durations";
import {
  activeLocale,
  englishResources,
  ensureNamespaces,
  formatAge,
  formatDateTime,
  formatNumber,
  i18n,
  localePreference,
  matchLocale,
  prepareI18n,
  STARTUP_NAMESPACES,
  setLocalePreference,
  systemLocale,
} from "./index";

/** A key outside the typed catalogue, for the fallback probe. */
const untyped = i18n.t as unknown as (key: string, options?: Record<string, unknown>) => string;

function setBrowserLanguages(languages: string[]) {
  Object.defineProperty(window.navigator, "languages", { configurable: true, value: languages });
  Object.defineProperty(window.navigator, "language", {
    configurable: true,
    value: languages[0] ?? "",
  });
}

afterEach(async () => {
  await setLocalePreference("en");
  window.localStorage.clear();
});

describe("matching a language tag", () => {
  it("maps each supported language and its regional variants", () => {
    expect(matchLocale("en-GB")).toBe("en");
    expect(matchLocale("es-419")).toBe("es");
    expect(matchLocale("ES_mx")).toBe("es");
    expect(matchLocale("ja-JP")).toBe("ja");
    expect(matchLocale("zh")).toBe("zh-CN");
    expect(matchLocale("zh-CN")).toBe("zh-CN");
    expect(matchLocale("zh-SG")).toBe("zh-CN");
    expect(matchLocale("zh-Hans-HK")).toBe("zh-CN");
  });

  it("does not hand Simplified Chinese to a Traditional Chinese reader", () => {
    expect(matchLocale("zh-TW")).toBeNull();
    expect(matchLocale("zh-HK")).toBeNull();
    expect(matchLocale("zh-Hant")).toBeNull();
    expect(matchLocale("fr-FR")).toBeNull();
    expect(matchLocale("")).toBeNull();
  });

  it("takes the first supported system language, else English", () => {
    expect(systemLocale(["fr-FR", "ja-JP", "es"])).toBe("ja");
    expect(systemLocale(["zh-TW", "es-ES"])).toBe("es");
    expect(systemLocale(["fr-FR", "de"])).toBe("en");
    expect(systemLocale([])).toBe("en");
  });
});

describe("lazy namespaces", () => {
  it("bundles only the four startup English namespaces eagerly", () => {
    expect(Object.keys(englishResources).sort()).toEqual([...STARTUP_NAMESPACES].sort());
  });

  it("translates boot-path device names and remote/pairing errors in all four locales with only startup namespaces", async () => {
    const { browserDeviceName } = await import("@/features/remote/deviceName");
    const { remoteErrorText } = await import("@/features/remote/remoteError");
    const ua =
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0.0.0 Safari/537.36";

    expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
    expect(i18n.hasResourceBundle("en", "pairing")).toBe(false);

    for (const locale of ["en", "es", "ja", "zh-CN"] as const) {
      await setLocalePreference(locale);
      const device = browserDeviceName(ua);
      expect(device, locale).toContain("Chrome");
      expect(device, locale).toContain("Windows");
      expect(device, locale).not.toContain("autoName");

      const linkErr = remoteErrorText({ kind: "otherConnect", params: { url: "https://r.test" } });
      expect(linkErr, locale).toContain("https://r.test");
      expect(linkErr, locale).not.toContain("otherConnect");

      const signInErr = remoteErrorText({ kind: "signInExpired" });
      expect(signInErr, locale).not.toContain("signInExpired");
      expect(signInErr, locale).not.toContain("connect.errors");

      const navLabel = i18n.t("sidebar:settingsNav.sections.hosts");
      expect(navLabel, locale).not.toContain("settingsNav");
    }

    // None of the boot-path lookups should have pulled in settings or pairing.
    expect(i18n.hasResourceBundle("en", "settings")).toBe(false);
    expect(i18n.hasResourceBundle("en", "pairing")).toBe(false);
  });

  it("loads a lazy namespace from a cold catalogue and reloads it on language switch", async () => {
    // Without global test preloading, non-startup namespaces start unloaded.
    expect(i18n.hasResourceBundle("en", "usage")).toBe(false);
    expect(i18n.hasResourceBundle("ja", "usage")).toBe(false);

    await ensureNamespaces(["usage", "pullRequests"]);
    expect(i18n.t("usage:title")).toBe("Usage");

    await setLocalePreference("ja");
    expect(i18n.t("usage:title")).toBe("使用量");
    expect(i18n.t("usage:title", { lng: "en" })).toBe("Usage");
  });
});

describe("switching the language", () => {
  it("applies at once, sets <html lang> and remembers the choice", async () => {
    await setLocalePreference("ja");
    expect(activeLocale()).toBe("ja");
    expect(i18n.t("sidebar:footer.settings")).toBe("設定");
    expect(document.documentElement.lang).toBe("ja");
    expect(window.localStorage.getItem("rein.locale")).toBe("ja");

    await setLocalePreference("zh-CN");
    expect(i18n.t("sidebar:footer.settings")).toBe("设置");
    expect(document.documentElement.lang).toBe("zh-CN");
  });

  it("lets the last of two quick choices win", async () => {
    const first = setLocalePreference("es");
    const second = setLocalePreference("ja");
    await Promise.all([first, second]);
    expect(activeLocale()).toBe("ja");
    expect(localePreference()).toBe("ja");
  });

  it("follows the system language when the choice is System", async () => {
    setBrowserLanguages(["es-MX", "en-US"]);
    await setLocalePreference("system");
    expect(activeLocale()).toBe("es");
    expect(i18n.t("common:save")).toBe("Guardar");

    setBrowserLanguages(["fr-FR"]);
    await setLocalePreference("system");
    expect(activeLocale()).toBe("en");
  });

  it("restores the saved choice before the first render", async () => {
    window.localStorage.setItem("rein.locale", "es");
    await prepareI18n();
    expect(localePreference()).toBe("es");
    expect(activeLocale()).toBe("es");
    expect(document.documentElement.lang).toBe("es");
  });

  it("ignores a stored value that is not a known language", async () => {
    window.localStorage.setItem("rein.locale", "klingon");
    setBrowserLanguages(["en-US"]);
    await prepareI18n();
    expect(localePreference()).toBe("system");
    expect(activeLocale()).toBe("en");
  });
});

describe("missing translations", () => {
  it("fall back to English, never to the raw key", async () => {
    i18n.addResource("en", "settings", "fallbackProbe", "Only in English");
    await setLocalePreference("ja");
    expect(untyped("settings:fallbackProbe")).toBe("Only in English");
  });
});

describe("plurals and formatting", () => {
  it("uses each language's plural rules", async () => {
    await ensureNamespaces(["settings"]);
    await setLocalePreference("es");
    await setLocalePreference("ja");
    await setLocalePreference("en");
    expect(i18n.t("settings:resume.observed", { count: 1 })).toBe("1 limit observed");
    expect(i18n.t("settings:resume.observed", { count: 3 })).toBe("3 limits observed");
    expect(i18n.t("settings:resume.observed", { count: 1, lng: "es" })).toBe("1 límite observado");
    expect(i18n.t("settings:resume.observed", { count: 3, lng: "es" })).toBe(
      "3 límites observados",
    );
    expect(i18n.t("settings:resume.observed", { count: 1, lng: "ja" })).toBe("上限を 1 件検出");
  });

  it("formats numbers, durations and relative times in the active language", async () => {
    const now = Date.parse("2026-11-25T12:00:00Z");
    expect(formatRelativeTime(now - 5 * 60_000, now)).toBe("5 minutes ago");
    expect(formatNumber(12345.5)).toBe("12,345.5");
    expect(formatDuration(2 * 3_600_000 + 30 * 60_000)).toBe("2 hr 30 min");

    await setLocalePreference("ja");
    expect(formatRelativeTime(now - 5 * 60_000, now)).toBe("5 分前");
    expect(formatDuration(6 * 3_600_000 + 30 * 60_000)).toBe("6時間30分");
    await setLocalePreference("es");
    expect(formatNumber(12345.5)).toBe("12.345,5");
  });

  it("reuses one number formatter per language and options", async () => {
    const Original = Intl.NumberFormat;
    let built = 0;
    // Counts constructions without changing what the formatter does.
    const Counting = function (this: unknown, ...args: ConstructorParameters<typeof Original>) {
      built += 1;
      return new Original(...args);
    } as unknown as typeof Intl.NumberFormat;
    Intl.NumberFormat = Counting;
    try {
      // Options no other test uses, so the first call has to build.
      const options = { minimumFractionDigits: 4, maximumFractionDigits: 4 };
      expect(formatNumber(1234.5, options)).toBe("1,234.5000");
      expect(formatNumber(99, { ...options })).toBe("99.0000");
      expect(built).toBe(1);

      await setLocalePreference("es");
      expect(formatNumber(1234.5, options)).toBe("1234,5000");
      expect(formatNumber(12345.5, options)).toBe("12.345,5000");
      expect(built).toBe(2);
    } finally {
      Intl.NumberFormat = Original;
    }
  });

  it("reuses one date formatter until the device's time zone changes", () => {
    const Original = Intl.DateTimeFormat;
    let built = 0;
    const Counting = function (this: unknown, ...args: ConstructorParameters<typeof Original>) {
      built += 1;
      return new Original(...args);
    } as unknown as typeof Intl.DateTimeFormat;
    // Options no other test uses, so the first call has to build.
    const options = { hour: "2-digit", minute: "2-digit", second: "2-digit" } as const;
    const at = "2026-11-25T12:00:00Z";
    const first = formatDateTime(at, options);
    Intl.DateTimeFormat = Counting;
    try {
      expect(formatDateTime(at, { ...options })).toBe(first);
      expect(built).toBe(0);

      vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(-845);
      vi.spyOn(Original.prototype, "resolvedOptions").mockReturnValue({
        timeZone: "Pacific/Chatham",
      } as Intl.ResolvedDateTimeFormatOptions);
      formatDateTime(at, options);
      // One to read the new zone, one to write times in it.
      expect(built).toBe(2);
      formatDateTime(at, options);
      expect(built).toBe(2);
    } finally {
      Intl.DateTimeFormat = Original;
      vi.restoreAllMocks();
    }
  });

  it("formats a compact age in one unit, past or ahead", async () => {
    const now = Date.parse("2026-11-25T12:00:00Z");
    expect(formatAge(now - 20_000, now)).toBe("now");
    expect(formatAge(new Date(now - 5 * 60_000).toISOString(), now)).toBe("5m");
    expect(formatAge(now - 3 * 3_600_000, now)).toBe("3h");
    expect(formatAge(now - 2 * 86_400_000, now)).toBe("2d");
    // A snooze wakes in the future; the age is the distance either way.
    expect(formatAge(now + 2 * 3_600_000, now)).toBe("2h");
    expect(formatAge("not a date", now)).toBe("—");

    await setLocalePreference("zh-CN");
    expect(formatAge(now - 5 * 60_000, now)).toBe("5分钟");
    expect(formatAge(now, now)).toBe("现在");
    await setLocalePreference("es");
    expect(formatAge(now - 5 * 60_000, now)).toBe("5min");
    expect(formatAge(now, now)).toBe("ahora");
  });

  it("writes a clock figure with the language's own units, no space inside CJK", async () => {
    expect(formatClock(125)).toBe("2m 05s");
    expect(formatClock(5_400)).toBe("1h 30m");
    expect(formatClock(9)).toBe("9s");
    expect(formatClockUnit(450, "millisecond")).toBe("450ms");

    await setLocalePreference("es");
    expect(formatClock(125)).toBe("2min 05s");
    expect(formatClock(5_400)).toBe("1h 30min");

    await setLocalePreference("ja");
    expect(formatClock(125)).toBe("2分05秒");
    expect(formatClock(5_400)).toBe("1時間30分");
    expect(formatClock(9)).toBe("9秒");
    expect(formatClockUnit(450, "millisecond")).toBe("450ミリ秒");
    expect(formatClockUnit(1.7, "second", { minimumFractionDigits: 1 })).toBe("1.7秒");

    await setLocalePreference("zh-CN");
    expect(formatClock(125)).toBe("2分05秒");
    expect(formatClock(5_400)).toBe("1小时30分");
    expect(formatClockUnit(450, "millisecond")).toBe("450毫秒");
  });

  it("says how many threads need you in each language's plural", async () => {
    await setLocalePreference("es");
    await setLocalePreference("en");
    expect(i18n.t("sidebar:showNeedsYou", { count: 1 })).toBe("Show sidebar. 1 thread needs you");
    expect(i18n.t("sidebar:showNeedsYou", { count: 3 })).toBe("Show sidebar. 3 threads need you");
    expect(i18n.t("sidebar:showNeedsYou", { count: 1, lng: "es" })).toBe(
      "Mostrar barra lateral. 1 hilo te necesita",
    );
  });
});
