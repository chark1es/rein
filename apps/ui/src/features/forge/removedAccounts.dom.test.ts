// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ClientRequest, ResponseBody } from "@/gen";
import { noteAccountAnswer, noteAccountsAdded, removedAccounts } from "./removedAccounts";

const desk = { machineId: null, journalId: "jrn_desk", hostId: "desk" };
const other = { machineId: null, journalId: "jrn_other", hostId: "other" };

const KINDS = [
  ["forge_remove_account", "forge_list_accounts", "forge_accounts"],
  ["linear_remove_account", "linear_list_accounts", "linear_accounts"],
  ["jira_remove_account", "jira_list_accounts", "jira_accounts"],
] as const;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(1_000);
  window.localStorage.clear();
});
afterEach(() => vi.useRealTimers());

describe.each(KINDS)("an account that was removed (%s)", (remove, list, type) => {
  const listed = (asked: number, computer: typeof desk) =>
    noteAccountAnswer(
      { type: list } as ClientRequest,
      { type, accounts: [{ account_id: "acct_1" }] } as unknown as ResponseBody,
      asked,
      computer,
    );
  beforeEach(() =>
    noteAccountAnswer(
      { type: remove, account_id: "acct_1" } as ClientRequest,
      { type: "ack" },
      900,
      desk,
    ),
  );

  it("is there again once its computer lists it, asked after the removal", () => {
    expect(removedAccounts()).toEqual(["acct_1"]);
    listed(1_001, desk);
    expect(removedAccounts()).toEqual([]);
  });

  it("is not by an answer to what was asked before, however late it comes", () => {
    vi.setSystemTime(9_000);
    listed(999, desk);
    expect(removedAccounts()).toEqual(["acct_1"]);
  });

  it("is not by the list of another computer, unless it is added there", () => {
    listed(1_001, other);
    expect(removedAccounts()).toEqual(["acct_1"]);
    noteAccountsAdded([{ account_id: "acct_1" }]);
    expect(removedAccounts()).toEqual([]);
  });
});
