// @vitest-environment jsdom

import { afterAll, describe, expect, it } from "vitest";

import { ensureNamespaces, i18n, LOCALES, setLocalePreference } from "./i18n";
import { commandName } from "./keybindingLabels";
import { COMMANDS } from "./keybindings";

await ensureNamespaces(["commands"]);

/**
 * Every command's name resolves to real text in every language. The catalogue
 * test flattens keys, so a flat `"composer.stash"` key beside a `composer`
 * object passes it while `t("commands:names.composer.stash")` returns the raw
 * key; this test goes through the lookup Settings → Shortcuts and the
 * shortcuts sheet use.
 */
describe("command names", () => {
  afterAll(async () => {
    await setLocalePreference("en");
  });

  for (const locale of LOCALES) {
    it(`resolves every command in ${locale}`, async () => {
      await setLocalePreference(locale);
      expect(i18n.language).toBe(locale);
      for (const { id } of COMMANDS) {
        const path = `names.${id}`;
        const stored = i18n.getResource(locale, "commands", path);
        expect(typeof stored, `${locale} ${path}`).toBe("string");
        const name = commandName(id);
        expect(name, `${locale} ${path}`).toBe(stored);
        expect(name).not.toContain(path);
        expect(name.trim()).not.toBe("");
      }
    });
  }
});
