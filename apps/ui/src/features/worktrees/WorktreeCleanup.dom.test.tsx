// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest } from "@/gen";

const daemon = vi.hoisted(() => ({
  cleanup: { after_days: null } as { after_days: number | null } | undefined,
  checkedAt: null as string | null,
  asked: [] as string[],
}));

vi.mock("@/lib/store/appStore", () => {
  const client = {
    request: async (body: ClientRequest) => {
      daemon.asked.push(body.type);
      if (body.type === "get_worktree_cleanup") {
        return {
          type: "worktree_cleanup",
          report: { checked_at: daemon.checkedAt, removed: [], kept: [] },
        };
      }
      if (body.type === "set_worktree_settings") {
        daemon.cleanup = body.settings.cleanup as typeof daemon.cleanup;
      }
      return {
        type: "worktree_settings",
        settings: { copy_env_files: true, cleanup: daemon.cleanup },
      };
    },
  };
  const state = { focus: "local" };
  return {
    clientFor: () => client,
    getClient: () => client,
    getState: () => state,
    onClientChange: () => () => undefined,
    pushToast: vi.fn(),
    sliceFor: () => ({ connection: { status: "online" }, hosts: {}, localHostId: "h" }),
    useApp: (selector: (value: unknown) => unknown) => selector(state),
  };
});

// The menu itself is not under test, only what a choice leads to.
vi.mock("@/components/common/ChipSelect", () => ({
  ChipSelect: ({
    options,
    onChange,
  }: {
    options: { value: string; label: string }[];
    onChange: (value: string) => void;
  }) =>
    options.map((option) => (
      <button key={option.value} type="button" onClick={() => onChange(option.value)}>
        {option.label}
      </button>
    )),
}));

import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { WorktreeCleanup } from "./WorktreeCleanup";

await ensureNamespaces(["settings", "thread"]);

const tick = (ms = 0) => act(async () => vi.advanceTimersByTimeAsync(ms));
const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }));
    await vi.advanceTimersByTimeAsync(0);
  });
let computers = 0;
const show = async () => {
  // Values are kept per computer, so each test has one of its own.
  computers += 1;
  render(<WorktreeCleanup computer={{ key: `m${computers}`, name: "atlas" } as never} />);
  await tick();
};

beforeAll(installPopupStubs);
beforeEach(() => {
  vi.useFakeTimers();
  Object.assign(daemon, { cleanup: { after_days: null }, checkedAt: null, asked: [] });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("Clean up finished worktrees", () => {
  it("names the days it was asked about for as long as the question shows", async () => {
    await show();
    await press("After 14 days");
    expect(screen.getByRole("alertdialog").textContent).toContain("unused for 14 days");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    // While it closes, it is still the same question.
    const closing = screen.queryByRole("alertdialog");
    expect(closing?.textContent ?? "").not.toContain("0 days");
  });

  it("follows the first check without the page being opened again", async () => {
    await show();
    await press("After 14 days");
    await press("Clean up");
    expect(screen.getByText(/Not checked yet/)).toBeTruthy();
    daemon.checkedAt = new Date(Date.now()).toISOString();
    await tick(60_000);
    expect(screen.queryByText(/Not checked yet/)).toBeNull();
    expect(screen.getByText(/^Last checked/)).toBeTruthy();
    // From then on nothing is asked every minute.
    const asked = daemon.asked.length;
    await tick(300_000);
    expect(daemon.asked).toHaveLength(asked);
  });

  it("asks an older daemon for no report", async () => {
    daemon.cleanup = undefined;
    await show();
    expect(daemon.asked).not.toContain("get_worktree_cleanup");
  });
});
