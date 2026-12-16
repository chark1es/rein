import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({ onClientChange: () => () => undefined }));

import { ensureNamespaces, i18n } from "@/lib/i18n";
import {
  applySetupFrame,
  applyUpdateFrame,
  dismissHarnessActivity,
  FINISHED_VISIBLE_MS,
  getHarnessActivity,
  type HarnessActivity,
  resetHarnessActivityForTests,
} from "./harnessActivity";
import { harnessPill } from "./SidebarHarnessPill";

await ensureNamespaces(["shell"]);

const text = (activity: HarnessActivity) => {
  const pill = harnessPill(activity);
  return pill ? i18n.t(`shell:${pill.key}`, { harness: pill.harness }) : null;
};

describe("the sidebar's harness pill (ADR-161)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    resetHarnessActivityForTests();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("names what runs, then how it ended", () => {
    expect(text({ running: [{ harness: "codex", kind: "update" }], last: null })).toBe(
      "Updating Codex…",
    );
    expect(
      text({
        running: [
          { harness: "codex", kind: "update" },
          { harness: "antigravity", kind: "install" },
        ],
        last: null,
      }),
    ).toBe("Updating agents…");
    expect(text({ running: [], last: { harness: "codex", kind: "update", ok: true } })).toBe(
      "Codex updated",
    );
    expect(
      text({ running: [], last: { harness: "antigravity", kind: "install", ok: false } }),
    ).toBe("Antigravity install failed");
    expect(text({ running: [], last: null })).toBeNull();
  });

  it("follows installs from setup frames and leaves sign-ins out", () => {
    applySetupFrame({ type: "started", harness: "codex", step: "sign_in", command: "x" });
    expect(getHarnessActivity().running).toEqual([]);
    applySetupFrame({ type: "started", harness: "antigravity", step: "install", command: "x" });
    expect(getHarnessActivity().running).toEqual([{ harness: "antigravity", kind: "install" }]);
    applySetupFrame({
      type: "finished",
      harness: "antigravity",
      step: "install",
      outcome: "failed",
      message: "no",
    });
    expect(getHarnessActivity().running).toEqual([]);
    expect(getHarnessActivity().last).toEqual({
      harness: "antigravity",
      kind: "install",
      ok: false,
    });
    // A failure stays until it is opened.
    vi.advanceTimersByTime(FINISHED_VISIBLE_MS * 2);
    expect(getHarnessActivity().last).not.toBeNull();
    dismissHarnessActivity();
    expect(getHarnessActivity().last).toBeNull();
  });

  it("fades a finished update after a moment", () => {
    applyUpdateFrame({ type: "output", harness: "codex", stream: "stdout", line: "x" });
    expect(getHarnessActivity().running).toEqual([{ harness: "codex", kind: "update" }]);
    applyUpdateFrame({
      type: "finished",
      harness: "codex",
      ok: true,
      message: "Updated.",
      from_version: "1",
      to_version: "2",
    });
    expect(getHarnessActivity().last).toEqual({ harness: "codex", kind: "update", ok: true });
    vi.advanceTimersByTime(FINISHED_VISIBLE_MS);
    expect(getHarnessActivity().last).toBeNull();
  });
});
