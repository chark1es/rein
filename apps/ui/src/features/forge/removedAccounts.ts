import type { ClientRequest, ResponseBody } from "@/gen";
import { isSameComputer, type ReachedComputer } from "@/lib/client/reached";
import { sharedKey } from "@/lib/sharedKey";

const KEY = "rein.forge.removed-accounts.v1";
/** Remembered at most; what a window still has of an account removed before those is long gone. */
const MAX_REMOVED = 200;

/** A removed account, with when the computer it was on said so. */
type Removed = { id: string; at?: number; computer?: ReachedComputer };

function parseRemoved(stored: string | null): Removed[] {
  try {
    const value: unknown = JSON.parse(stored ?? "null");
    if (!Array.isArray(value)) return [];
    return value.flatMap((entry: unknown) => {
      if (typeof entry === "string") return [{ id: entry }];
      return typeof (entry as Partial<Removed> | null)?.id === "string" ? [entry as Removed] : [];
    });
  } catch {
    return [];
  }
}

/**
 * Accounts removed on this device. Whatever some window still wants to store for one of
 * them is refused, until it is there again: a computer restored from a copy knows it by
 * the id it had.
 */
const removed = sharedKey<Removed[]>({ key: KEY, parse: parseRemoved });

export function noteAccountRemoved(id: string, computer?: ReachedComputer): void {
  const entry: Removed = { id, at: Date.now(), ...(computer ? { computer } : {}) };
  removed.change((all) => [...all.filter((each) => each.id !== id), entry].slice(-MAX_REMOVED));
}

/** Takes the accounts among these that `isBack` says yes to off the list. */
function takeOff(
  accounts: readonly { account_id: string }[],
  isBack: (entry: Removed) => boolean,
): void {
  const ids = new Set(accounts.map(({ account_id }) => account_id));
  const stays = (entry: Removed) => !(ids.has(entry.id) && isBack(entry));
  removed.change((all) => (all.every(stays) ? all : all.filter(stays)));
}

export const noteAccountsAdded = (accounts: readonly { account_id: string }[]): void =>
  takeOff(accounts, () => true);

/**
 * Looks at each answer of a computer for what it says of its accounts: that one was
 * removed, or which it has. A list only counts for that very computer, and only where it
 * was `asked` for after the removal: an answer from before still names the account.
 */
export function noteAccountAnswer(
  request: ClientRequest,
  answer: ResponseBody,
  asked: number,
  computer: ReachedComputer | undefined,
): void {
  switch (request.type) {
    case "forge_remove_account":
    case "linear_remove_account":
    case "jira_remove_account":
      noteAccountRemoved(request.account_id, computer);
  }
  switch (answer.type) {
    case "forge_accounts":
    case "linear_accounts":
    case "jira_accounts":
      takeOff(
        // Whatever this thinks of an answer, the request it belongs to has succeeded.
        Array.isArray(answer.accounts) ? answer.accounts : [],
        (entry) =>
          entry.at !== undefined &&
          asked > entry.at &&
          entry.computer !== undefined &&
          computer !== undefined &&
          isSameComputer(entry.computer, computer),
      );
  }
}

export const removedAccounts = (): readonly string[] => removed.read().map(({ id }) => id);

/** Told each account that another window removed. */
export function onAccountRemovedElsewhere(listener: (accountId: string) => void): void {
  if (typeof window === "undefined") return;
  let known = new Set(removedAccounts());
  window.addEventListener("storage", ({ key }) => {
    if (key !== KEY && key !== null) return;
    const now = removedAccounts();
    const added = now.filter((id) => !known.has(id));
    known = new Set(now);
    for (const id of added) listener(id);
  });
}
