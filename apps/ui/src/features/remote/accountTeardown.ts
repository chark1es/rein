/** What else ends with the account on this device (side sessions, ADR-138). */
const accountTeardowns = new Set<() => void>();

/**
 * Runs `teardown` whenever this device leaves the account (sign-out or
 * account deletion), before the app reconnects. Features loaded later
 * register here, so nothing of the account keeps running in them.
 */
export function onAccountTeardown(teardown: () => void): () => void {
  accountTeardowns.add(teardown);
  return () => accountTeardowns.delete(teardown);
}

export function runAccountTeardowns(): void {
  for (const teardown of [...accountTeardowns]) {
    try {
      teardown();
    } catch {
      // One feature's cleanup never keeps the person signed in.
    }
  }
}
