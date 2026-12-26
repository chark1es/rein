import { describe, expect, it, vi } from "vitest";

import type { ServerBrowserPrefs } from "@/gen";
import {
  PROFILE_FILE_MAX_BYTES,
  parseProfileFile,
  profileFileText,
  readProfileFile,
} from "./profileFile";

const prefs: ServerBrowserPrefs = {
  appearance: "dark",
  language: "de-DE",
  home_page: "https://example.com/private",
};
const good = {
  format: "rein.server-browser-preferences",
  version: 1,
  appearance: "dark",
  language: "de-DE",
  time_zone: null,
};
const problem = (value: unknown) => {
  const result = parseProfileFile(typeof value === "string" ? value : JSON.stringify(value));
  return result.ok ? null : result.problem;
};

describe("a profile's preferences file", () => {
  it("holds the three preferences and never the home page", () => {
    expect(JSON.parse(profileFileText(prefs))).toEqual(good);
    expect(parseProfileFile(profileFileText(prefs))).toEqual({
      ok: true,
      prefs: { appearance: "dark", language: "de-DE", time_zone: null },
    });
  });

  it("says what is wrong with a file it refuses", () => {
    const { time_zone: _, ...short } = good;
    expect(problem("{")).toBe("notJson");
    for (const other of [null, [], "1", {}, [good], { ...good, format: "rein.theme" }]) {
      expect(problem(other), JSON.stringify(other)).toBe("notPreferences");
    }
    expect(problem({ ...good, version: "1" })).toBe("notPreferences");
    expect(problem({ ...good, version: 2 })).toBe("newer");
    expect(problem(short)).toBe("missing");
    expect(problem({ ...good, appearance: "sepia" })).toBe("badAppearance");
  });

  it("refuses every field that is not one of its own", () => {
    for (const key of ["cookies", "token", "home_page", "url", "name", "agents", "Language"]) {
      expect(problem({ ...good, [key]: "x" }), key).toBe("extra");
    }
    const proto = JSON.stringify(good).replace("{", '{"__proto__":{"token":"x"},');
    expect(problem(proto)).toBe("extra");
  });

  it("takes only a language code and a time zone's name", () => {
    for (const language of ["", " de", "--no-sandbox", "https://x.test", "de\n", 7]) {
      expect(problem({ ...good, language }), String(language)).toBe("badLanguage");
    }
    for (const zone of ["", "../etc", "Europe/", "a b", "https://x.test", 1, "x".repeat(65)]) {
      expect(problem({ ...good, time_zone: zone }), String(zone)).toBe("badTimeZone");
    }
    for (const zone of ["UTC", "Etc/GMT+1", "America/Argentina/Buenos_Aires"]) {
      expect(problem({ ...good, time_zone: zone }), zone).toBeNull();
    }
  });

  it("does not open a file that is too large, and says when one cannot be read", async () => {
    const text = vi.fn(async () => JSON.stringify(good));
    const large = { size: PROFILE_FILE_MAX_BYTES + 1, text } as unknown as File;
    expect(await readProfileFile(large)).toEqual({ ok: false, problem: "tooLarge" });
    expect(text).not.toHaveBeenCalled();
    const gone = { size: 10, text: () => Promise.reject(new Error("gone")) } as unknown as File;
    expect(await readProfileFile(gone)).toEqual({ ok: false, problem: "unreadable" });
  });
});
