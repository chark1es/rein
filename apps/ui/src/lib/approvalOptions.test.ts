import { describe, expect, it } from "vitest";

import { optionDecision } from "./approvalOptions";

describe("optionDecision", () => {
  it("uses the decision the daemon names", () => {
    expect(optionDecision({ id: "x", label: "No", decision: "deny" })).toBe("deny");
    expect(optionDecision({ id: "decline", label: "Deny", decision: "approve" })).toBe("approve");
  });

  it("never approves an older daemon's unannotated Deny or Cancel option", () => {
    for (const id of ["decline", "denied", "deny", "reject", "reject_once", "reject_always"]) {
      expect(optionDecision({ id, label: "Deny" })).toBe("deny");
    }
    for (const id of ["cancel", "abort"]) {
      expect(optionDecision({ id, label: "Cancel" })).toBe("cancel");
    }
    for (const id of ["accept", "acceptForSession", "approved", "once", "always"]) {
      expect(optionDecision({ id, label: "Approve" })).toBe("approve");
    }
  });
});
