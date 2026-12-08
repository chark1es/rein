/**
 * The text a send carries: what was typed, then a line for each chip
 * (ADR-119). The lines are written in the person's language, like the rest
 * of their message.
 */
import { type ComposerReference, serializeMessage } from "@/lib/composerReferences";
import { harnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { getState } from "@/lib/store/appStore";

export function composerMessage(text: string, references: readonly ComposerReference[]): string {
  if (references.length === 0) return text;
  const state = getState();
  return serializeMessage(
    text,
    references,
    {
      thread: (values) =>
        values.harness && values.workspace
          ? i18n.t("composer:references.sent.thread", values)
          : i18n.t("composer:references.sent.threadBare", values),
      threadLatest: (values) => i18n.t("composer:references.sent.threadLatest", values),
      pr: (values) => i18n.t("composer:references.sent.pr", values),
    },
    {
      thread: (id) => state.threads[id],
      log: (id) => state.logs[id],
      harnessName: (summary) => harnessLabel(summary.harness),
    },
  );
}
