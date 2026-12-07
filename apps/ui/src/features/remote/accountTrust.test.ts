import { describe, expect, it } from "vitest";

import type { MachineSummary } from "@/gen";

import { vouchedForByAccount } from "./accountTrust";

const machine = (id: string, trust?: boolean): MachineSummary => ({
  id,
  name: id,
  online: true,
  last_seen: null,
  daemon_device_id: `${id}-daemon`,
  hosts: [],
  addresses: [],
  ...(trust === undefined ? {} : { account_trusted: trust }),
});

describe("vouchedForByAccount", () => {
  it("is true only for this computer, and only when rein-connect says so", () => {
    expect(vouchedForByAccount([machine("desk", true)], "desk")).toBe(true);
  });

  it("keeps the pairing code for an older relay, which omits the word", () => {
    expect(vouchedForByAccount([machine("desk")], "desk")).toBe(false);
  });

  it("keeps the pairing code for an older daemon, which the relay does not vouch for", () => {
    expect(vouchedForByAccount([machine("desk", false)], "desk")).toBe(false);
  });

  it("does not borrow another computer's trust", () => {
    expect(vouchedForByAccount([machine("desk", false), machine("laptop", true)], "desk")).toBe(
      false,
    );
  });

  it("keeps the pairing code while this computer is unknown", () => {
    expect(vouchedForByAccount([machine("desk", true)], null)).toBe(false);
    expect(vouchedForByAccount([], "desk")).toBe(false);
  });
});
