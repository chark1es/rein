/**
 * The text a send carries: what was typed, then a line for each chip
 * (ADR-119). The lines are written in the person's language, like the rest
 * of their message.
 */
import { type ComposerReference, chipKey } from "@/lib/composerReferences";
import { harnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { serializeMessage } from "@/lib/referenceText";
import { getState, type MachineSlice } from "@/lib/store/appStore";

/**
 * The chips a send carries after it waited for its files: those there `now`,
 * so none looks sent without being sent. Once the person `wroteOn`, a chip
 * added since belongs to the message they are writing, not to this one, also one
 * that was taken out and added again.
 */
export function chipsToSend(
  pressed: readonly ComposerReference[],
  now: readonly ComposerReference[],
  wroteOn: boolean,
): ComposerReference[] {
  if (!wroteOn) return [...now];
  const keys = new Set(pressed.map(chipKey));
  return now.filter((reference) => keys.has(chipKey(reference)));
}

export function composerMessage(
  text: string,
  references: readonly ComposerReference[],
  /** The threads of the computer the message is for; the one in front by default. */
  state: Pick<MachineSlice, "threads" | "logs"> = getState(),
): string {
  if (references.length === 0) return text;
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
