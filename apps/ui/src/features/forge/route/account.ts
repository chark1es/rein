import { useCallback, useState } from "react";

import type { ForgeAccount, ForgeCapabilityEntry, ForgeRepoRef } from "@/gen";
import type { MachineKey } from "@/lib/store/machines";
import { accountsForRepo } from "../store";
import { repoKey } from "./choice";

export type Access = { accounts: ForgeAccount[]; capabilities: ForgeCapabilityEntry[] };

/** One computer's accounts: undefined while they are being read. */
export type AccessRead = Access | "failed" | undefined;

/** The account one repository's pull requests are read and changed with. */
export type PrAccount = {
  /**
   * `reading`: the accounts are not known yet, so nothing may be sent.
   * `choose`: the account chosen before is gone, and only the person can say
   * which one takes its place.
   */
  status: "reading" | "choose" | "ready";
  /**
   * Named in every request. Null only when no known account matches, which
   * leaves it to the daemon: it takes the only match and refuses several.
   */
  id: string | null;
  account: ForgeAccount | undefined;
  /** Every account that serves the repository. */
  candidates: ForgeAccount[];
  /** The person picked it; otherwise it is the only one, or the first. */
  chosen: boolean;
};

/**
 * Which of a computer's accounts serves `repo`.
 *
 * As on the Issues page, the first match is used until the person picks
 * another. A pick that is gone never falls back to a different account.
 */
export function resolveAccount(
  read: AccessRead,
  repo: ForgeRepoRef,
  choice: string | undefined,
): PrAccount {
  const none = { id: null, account: undefined, candidates: [], chosen: false };
  if (read === undefined) return { ...none, status: "reading" };
  if (read === "failed") {
    return { ...none, status: "ready", id: choice ?? null, chosen: choice !== undefined };
  }
  const candidates = accountsForRepo(read.accounts, repo);
  // Keep a saved id on the request even when the last account disappeared.
  // The daemon can report it missing, but cannot use a newly added login.
  if (candidates.length === 0) {
    return { ...none, status: "ready", id: choice ?? null, chosen: choice !== undefined };
  }
  const account =
    choice === undefined
      ? candidates[0]
      : candidates.find((candidate) => candidate.account_id === choice);
  if (!account) return { ...none, status: "choose", candidates };
  return {
    status: "ready",
    id: account.account_id,
    account,
    candidates,
    chosen: choice !== undefined,
  };
}

export const ACCOUNTS_KEY = "rein.pr-accounts.v1";

type Choices = Record<string, string>;

/** An account id belongs to one computer, so the choice names it too. */
export function accountChoiceKey(machine: MachineKey, repo: ForgeRepoRef): string {
  return `${machine} ${repoKey(repo)}`;
}

export function parseAccountChoices(raw: string | null): Choices {
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(
      Object.entries(value).filter(
        (entry): entry is [string, string] => typeof entry[1] === "string" && entry[1] !== "",
      ),
    );
  } catch {
    return {};
  }
}

function readChoices(): Choices {
  try {
    return parseAccountChoices(window.localStorage.getItem(ACCOUNTS_KEY));
  } catch {
    return {};
  }
}

/**
 * The accounts picked on this device. The page keeps the ones it opened with:
 * a pick in another window must not change whose account this one writes with.
 */
export function useAccountChoices(): {
  choices: Choices;
  choose: (machine: MachineKey, repo: ForgeRepoRef, accountId: string) => void;
} {
  const [choices, setChoices] = useState(readChoices);
  const choose = useCallback((machine: MachineKey, repo: ForgeRepoRef, accountId: string) => {
    const picked = { [accountChoiceKey(machine, repo)]: accountId };
    setChoices((current) => ({ ...current, ...picked }));
    try {
      window.localStorage.setItem(ACCOUNTS_KEY, JSON.stringify({ ...readChoices(), ...picked }));
    } catch {
      // A blocked storage still leaves the choice working for this session.
    }
  }, []);
  return { choices, choose };
}
