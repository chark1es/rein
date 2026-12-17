import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({ onClientChange: () => () => undefined }));

import type { ReadyInfo } from "@/lib/client/types";
import { ensureNamespaces, i18n } from "@/lib/i18n";
import {
  applySetupFrame,
  applyUpdateFrame,
  dismissHarnessActivity,
  FINISHED_VISIBLE_MS,
  followHarnessClient,
  getHarnessActivity,
  type HarnessActivity,
  RUN_UNHEARD_MS,
  resetHarnessActivityForTests,
  setActivityMachine,
} from "./harnessActivity";
import { clearHarnessLogs, harnessLog } from "./harnessLogs";
import { harnessPill } from "./SidebarHarnessPill";

await ensureNamespaces(["shell", "settings"]);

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
    expect(
      text({ running: [], last: { harness: "codex", kind: "update", ok: true, end: "done" } }),
    ).toBe("Codex updated");
    expect(
      text({
        running: [],
        last: { harness: "antigravity", kind: "install", ok: false, end: "failed" },
      }),
    ).toBe("Antigravity install failed");
    expect(
      text({ running: [], last: { harness: "codex", kind: "update", ok: false, end: "outdated" } }),
    ).toBe("Codex still needs an update");
    expect(
      text({ running: [], last: { harness: "codex", kind: "update", ok: false, end: "lost" } }),
    ).toBe("Lost track of Codex");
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
      end: "failed",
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
    expect(getHarnessActivity().last).toEqual({
      harness: "codex",
      kind: "update",
      ok: true,
      end: "done",
    });
    vi.advanceTimersByTime(FINISHED_VISIBLE_MS);
    expect(getHarnessActivity().last).toBeNull();
  });

  /** ADR-161: an update that changed nothing is never shown as updated. */
  it("says an update that changed nothing still needs doing, and keeps saying it", () => {
    applyUpdateFrame({ type: "output", harness: "codex", stream: "stdout", line: "x" });
    applyUpdateFrame({
      type: "finished",
      harness: "codex",
      ok: false,
      message: "Codex is still at 1.",
      from_version: "1",
      to_version: "1",
      outcome: "still_outdated",
      reason: "homebrew_behind",
    });
    expect(text(getHarnessActivity())).toBe("Codex still needs an update");
    vi.advanceTimersByTime(FINISHED_VISIBLE_MS * 2);
    expect(text(getHarnessActivity())).toBe("Codex still needs an update");
  });

  /** Opus r2 nit: nothing was installed, so the pill does not say "updated". */
  it("says an update that found it current is up to date", () => {
    applyUpdateFrame({ type: "output", harness: "codex", stream: "stdout", line: "x" });
    applyUpdateFrame({
      type: "finished",
      harness: "codex",
      ok: true,
      message: "Codex is already up to date at 1.",
      from_version: "1",
      to_version: "1",
      outcome: "already_current",
    });
    expect(text(getHarnessActivity())).toBe("Codex is up to date");
  });

  /** A finish lost while the connection was down does not spin for ever. */
  it("settles a run when the same connection comes back", () => {
    const readies = new Set<(info: ReadyInfo) => void>();
    followHarnessClient({
      onReady: (listener) => {
        readies.add(listener);
        return () => readies.delete(listener);
      },
    });
    applySetupFrame({ type: "started", harness: "antigravity", step: "install", command: "x" });
    expect(text(getHarnessActivity())).toBe("Installing Antigravity…");
    // A replayed handshake (a computer brought to the front) is not a reconnect.
    for (const listener of [...readies]) listener({ reconnected: false } as ReadyInfo);
    expect(text(getHarnessActivity())).toBe("Installing Antigravity…");
    for (const listener of [...readies]) listener({ reconnected: true } as ReadyInfo);
    followHarnessClient(null);
    expect(getHarnessActivity().running).toEqual([]);
    expect(text(getHarnessActivity())).toBe("Lost track of Antigravity");
  });

  /** A finish dropped on a live connection: the pill settles past the daemon's limit. */
  it("settles a run whose end never comes", () => {
    applyUpdateFrame({ type: "output", harness: "codex", stream: "stdout", line: "x" });
    vi.advanceTimersByTime(RUN_UNHEARD_MS - 1);
    expect(getHarnessActivity().running).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(getHarnessActivity().running).toEqual([]);
    expect(text(getHarnessActivity())).toBe("Lost track of Codex");
  });

  /** The pill can open a run's log after the page that streamed it is gone. */
  it("keeps the front machine's logs apart from any page", () => {
    clearHarnessLogs();
    setActivityMachine(() => "m-front");
    applyUpdateFrame({
      type: "output",
      harness: "codex",
      stream: "stdout",
      line: "npm error EACCES",
    });
    applyUpdateFrame({
      type: "finished",
      harness: "codex",
      ok: false,
      message: "exited with code 243",
      from_version: "1",
      to_version: "1",
      outcome: "failed",
      reason: "permission_denied",
    });
    const log = harnessLog("m-front", "codex");
    expect(log?.lines).toEqual(["npm error EACCES"]);
    expect(log?.result).toMatchObject({ ok: false, reason: "permission_denied" });
  });
});

describe("how a run ended, in words (ADR-161)", () => {
  /** Opus r2 nit: a newer daemon's reason this app has no words for. */
  it("shows the daemon's own sentence for a reason it does not know", async () => {
    const { harnessResultDetail, harnessResultText } = await import("./harnessText");
    const result = {
      ok: false,
      message: "The update command exited with code 9. Something new happened.",
      outcome: "failed" as const,
      reason: "something_new" as never,
    };
    const line = harnessResultText(result);
    expect(line).toContain("Something new happened.");
    expect(line).not.toContain("something_new");
    expect(harnessResultDetail(result)).toBeNull();
  });
});
