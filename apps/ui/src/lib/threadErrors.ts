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
