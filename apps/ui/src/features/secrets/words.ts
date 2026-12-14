import { ensureLazyEnglish, i18n, useActiveLocale } from "@/lib/i18n";

/*
 * This chunk's words, read through rein's own i18n module rather than
 * `react-i18next`, so the chunk shares no vendor module with the startup
 * bundle that the existing lazy screens do not (ADR-151).
 */

/** Loads the English catalogue before the first render. */
export function ready(): Promise<void> {
  return ensureLazyEnglish("secrets");
}

/** `t` for the `secrets` namespace, again on every language change. */
export function useSecretsWords() {
  useActiveLocale();
  return i18n.getFixedT(null, "secrets");
}
