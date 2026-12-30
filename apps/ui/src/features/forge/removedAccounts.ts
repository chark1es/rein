import { sharedKey, textsIn } from "@/lib/sharedKey";

const KEY = "rein.forge.removed-accounts.v1";
/** Remembered at most; what a window still has of an account removed before those is long gone. */
const MAX_REMOVED = 200;

/**
 * Accounts removed on this device. Whatever some window still wants to store for one of
 * them is refused, until it is added again: a computer restored from a copy knows it by
 * the id it had.
 */
const removed = sharedKey<string[]>({ key: KEY, parse: textsIn });

export function noteAccountRemoved(accountId: string): void {
  removed.change((ids) =>
    ids.includes(accountId) ? ids : [...ids, accountId].slice(-MAX_REMOVED),
  );
}

export function noteAccountsAdded(accounts: readonly { account_id: string }[]): void {
  const isAdded = (id: string) => accounts.some(({ account_id }) => account_id === id);
  removed.change((ids) => (ids.some(isAdded) ? ids.filter((id) => !isAdded(id)) : ids));
}

export const removedAccounts = (): readonly string[] => removed.read();

/** Told each account that another window removed. */
export function onAccountRemovedElsewhere(listener: (accountId: string) => void): void {
  if (typeof window === "undefined") return;
  let known = new Set(removed.read());
  window.addEventListener("storage", ({ key }) => {
    if (key !== KEY && key !== null) return;
    const now = removed.read();
    const added = now.filter((id) => !known.has(id));
    known = new Set(now);
    for (const id of added) listener(id);
  });
}
