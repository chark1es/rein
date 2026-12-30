/** What else ends with the account on this device (side sessions, ADR-138). */
const accountTeardowns = new Set<() => void>();

/**
 * Runs `teardown` whenever this device leaves the account (sign-out or
 * account deletion), before the app reconnects. Features loaded later
 * register here, so nothing of the account keeps running in them.
 *
 * A teardown ends what this tab holds in memory, and nothing else. Another tab
 * may have signed the device out before, and what is stored is the next
 * account's then: whatever is stored for an account is forgotten in one place,
 * `forgetAccountHere` in `remoteStore.ts`, which asks whose it is (ADR-321). One that
 * notes something for afterwards (`lib/oldHosts.ts`) asks that itself.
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
