import type { TFunction } from "i18next";

/** Older daemons journaled Claude's skipped hook check as an error with no
 * hint or retry. Keep the match narrow so a blocked action stays prominent. */
export function isLegacyHookNotice(row: {
  message: string;
  hint: string | null;
  retryable: boolean;
}): boolean {
  return (
    !row.retryable &&
    row.hint === null &&
    /^A hook didn['’]t answer in time, so it didn['’]t check this action\.$/.test(row.message)
  );
}

/**
 * The harness a turn waits for, when an error row is only the notice that
 * its CLI is being updated (crates/rein-daemon/src/harness_versions.rs
 * `update_wait_notice`, ADR-227). Such a row is not a failure: it is shown
 * quietly, never asks for attention, and goes once its turn has ended.
 */
export function harnessUpdateWait(message: string): string | null {
  const waiting =
    /^(.+) is being updated on this computer\. This turn starts once the update finishes\.$/.exec(
      message,
    );
  return waiting?.[1] ?? null;
}

/**
 * A thread error row in the person's language, when the daemon's wording is
 * one the UI knows.
 *
 * Error rows carry the daemon's English sentence. The few the person is told
 * to act on are matched here by their exact wording (kept in step with the
 * daemon) and shown translated; any other row is shown as the daemon wrote it.
 */
export function localizeThreadError(
  message: string,
  hint: string | null,
  t: TFunction<"threadShell">,
): { message: string; hint: string | null } {
  // crates/rein-daemon/src/threads/context.rs
  if (
    message ===
    "Your message and attachments are too large. Shorten the message, remove attachments, or choose a model with a larger context window."
  ) {
    return { message: t("turn.errors.contextTooLarge"), hint: null };
  }
  if (
    message === "The context is full. Let background work finish or stop it before trying again."
  ) {
    return { message: t("turn.errors.contextBusy"), hint: null };
  }
  if (
    message === "The context is full. Answer or dismiss the pending request before trying again."
  ) {
    return { message: t("turn.errors.contextApproval"), hint: null };
  }
  // crates/rein-daemon/src/threads.rs `routed_without_model`.
  const routed = /^This harness now routes through (.+); choose one of its models$/.exec(message);
  if (routed) {
    return {
      message: t("turn.errors.routedWithoutModel", { profile: routed[1] }),
      hint: t("turn.errors.routedWithoutModelHint"),
    };
  }
  // crates/rein-daemon/src/threads.rs `EndedCrons::message` (ADR-228).
  const crons =
    /^The agent's (?:idle session was ended after (\d+) hours|session ended), and the (?:1 scheduled job|(\d+) scheduled jobs) \(CronCreate or \/loop\) it kept stopped with it$/.exec(
      message,
    );
  if (crons) {
    const count = crons[2] === undefined ? 1 : Number(crons[2]);
    return {
      message:
        crons[1] === undefined
          ? t("turn.errors.cronsEnded", { count })
          : t("turn.errors.cronsEndedCeiling", { count, hours: Number(crons[1]) }),
      hint: t("turn.errors.cronsEndedHint"),
    };
  }
  // crates/rein-daemon/src/harness_versions.rs `update_wait_notice` and
  // `update_wait_failed` (ADR-227).
  const waiting = harnessUpdateWait(message);
  if (waiting !== null) {
    return { message: t("turn.errors.harnessUpdating", { harness: waiting }), hint: null };
  }
  const tooLong =
    /^The (.+) update on this computer is still running, so this turn did not start\.$/.exec(
      message,
    );
  if (tooLong) {
    return {
      message: t("turn.errors.harnessUpdateTooLong", { harness: tooLong[1] }),
      hint: t("turn.errors.harnessUpdateTooLongHint"),
    };
  }
  return { message, hint };
}
