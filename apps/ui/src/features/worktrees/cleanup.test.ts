import { beforeAll, describe, expect, it } from "vitest";

import type { WorktreeKept } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { cleanupDayOptions, cleanupNeedsConfirmation, keptReason } from "./cleanup";

describe("the automatic worktree cleanup", () => {
  beforeAll(() => ensureNamespaces(["settings"]));

  it("asks before it deletes more than it did", () => {
    expect(cleanupNeedsConfirmation(null, 30)).toBe(true);
    expect(cleanupNeedsConfirmation(30, 7)).toBe(true);
    expect(cleanupNeedsConfirmation(7, 30)).toBe(false);
    expect(cleanupNeedsConfirmation(7, null)).toBe(false);
  });

  it("offers a stored wait that is not in the list", () => {
    expect(cleanupDayOptions(null)).toEqual([7, 14, 30, 90]);
    expect(cleanupDayOptions(21)).toEqual([7, 14, 21, 30, 90]);
  });

  it("says why a worktree stays, whatever a newer daemon calls it", () => {
    expect(keptReason({ reason: "not_merged" })).toBe("Its last commit is not known to be merged");
    expect(keptReason({ reason: "refused", detail: "has uncommitted changes" })).toBe(
      "A check before the removal refused it · has uncommitted changes",
    );
    expect(keptReason({ reason: "something_new" as WorktreeKept })).toBe(
      "A check before the removal refused it",
    );
  });
});
