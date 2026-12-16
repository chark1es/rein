/**
 * How a harness run ended, in the person's language (ADR-161). The daemon
 * sends a stable reason code with its own English sentence; this words the
 * code, and the sentence stays in the log underneath.
 */

import type { HarnessUpdateReason } from "@/gen";
import { i18n } from "@/lib/i18n";

import type { HarnessResult } from "./harnessStore";

/**
 * One reason, in words; `null` for a code this app does not know (a newer
 * daemon's), so the daemon's own sentence is shown instead.
 */
export function harnessReasonText(reason: HarnessUpdateReason): string | null {
  if (!i18n.exists(`settings:harnesses.reason.${reason}`)) return null;
  return i18n.t(`settings:harnesses.reason.${reason}`);
}

/** Whether the run is one that did not do its job (a failure, or still not updated). */
export function harnessResultBad(result: HarnessResult): boolean {
  return !result.ok && !result.interrupted;
}

/**
 * The line a finished run shows: rein's own words for a success or a run
 * this app lost track of, the translated reason for one that did not update
 * (falling back to the daemon's sentence from an older daemon).
 */
export function harnessResultText(result: HarnessResult): string {
  if (result.ok || result.interrupted) return result.message;
  const why = result.reason ? harnessReasonText(result.reason) : null;
  switch (result.outcome) {
    case "still_outdated": {
      const lead = i18n.t("settings:harnesses.outcome.stillOutdated");
      return why ? `${lead} · ${why}` : `${lead} · ${result.message}`;
    }
    case "not_found":
      return i18n.t("settings:harnesses.outcome.notFound");
    default:
      return `${i18n.t("settings:harnesses.failed")} · ${why ?? result.message}`;
  }
}

/**
 * The daemon's own sentence, shown under the translated words when they
 * differ (it may name a path or an exit code the reason does not).
 */
export function harnessResultDetail(result: HarnessResult): string | null {
  if (result.ok || result.interrupted || !result.reason) return null;
  // Already the main line when the reason has no words here.
  if (!harnessReasonText(result.reason)) return null;
  return i18n.t("settings:harnesses.daemonSaid", { message: result.message });
}
