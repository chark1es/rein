import type { TFunction } from "i18next";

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
  t: TFunction<"thread">,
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
  return { message, hint };
}
