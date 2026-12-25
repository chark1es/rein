// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { GitActionsApi } from "@/features/git-actions/store";
import type { GitThreadStatus, MissingWorktree, ThreadSummary, WorktreeRestore } from "@/gen";
import "@/lib/i18n";

const moved = vi.hoisted(() => ({ ids: [] as string[] }));
vi.mock("@/features/threads/extras", () => ({
  openMoveThread: (id: string) => moved.ids.push(id),
  useThreadExtras: () => true,
}));

import { MissingWorktreeBar } from "./MissingWorktreeBar";
import { noteMissingWorktree } from "./missingWorktree";

const COMMIT = "0123456789abcdef0123456789abcdef01234567";

function gone(restore: WorktreeRestore): MissingWorktree {
  return { path: "/w/feat-x", branch: "feat/x", restore };
}

function status(missing?: MissingWorktree): GitThreadStatus {
  return { missing_worktree: missing } as unknown as GitThreadStatus;
}

function api(patch: Partial<Record<"status" | "restoreWorktree", unknown>> = {}) {
  return {
    status: vi.fn(async () => status()),
    restoreWorktree: vi.fn(async () => status()),
    ...patch,
  } as unknown as GitActionsApi & {
    status: ReturnType<typeof vi.fn>;
    restoreWorktree: ReturnType<typeof vi.fn>;
  };
}

function show(git: GitActionsApi, patch: Record<string, unknown> = {}, readStatus = false) {
  const summary = { thread_id: "th", agent_state: "done", ...patch } as unknown as ThreadSummary;
  return render(<MissingWorktreeBar summary={summary} readStatus={readStatus} git={git} />);
}

afterEach(() => {
  cleanup();
  noteMissingWorktree("th", null);
  moved.ids = [];
});

describe("MissingWorktreeBar", () => {
  it("shows nothing while the worktree is there, or a turn is bringing it back", () => {
    const { container, unmount } = show(api());
    expect(container.textContent).toBe("");
    unmount();
    noteMissingWorktree("th", gone({ state: "ready" }));
    expect(show(api(), { active_turn_id: "turn" }).container.textContent).toBe("");
  });

  it("says the next message brings it back, and restores it at once when asked", async () => {
    noteMissingWorktree("th", gone({ state: "ready" }));
    const git = api();
    const { container } = show(git);
    expect(screen.getByText(/next message checks feat\/x out again/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Restore now" }));
    await waitFor(() => expect(container.textContent).toBe(""));
    expect(git.restoreWorktree).toHaveBeenCalledWith("th", null);
  });

  it("shows a Restore, and why it failed, on its own thread only", async () => {
    noteMissingWorktree("th", gone({ state: "ready" }));
    noteMissingWorktree("other", gone({ state: "ready" }));
    let refuse: (cause: Error) => void = () => undefined;
    const git = api({
      restoreWorktree: vi.fn(
        () =>
          new Promise((_, reject) => {
            refuse = reject;
          }),
      ),
      status: vi.fn(async () => status(gone({ state: "ready" }))),
    });
    const bar = (thread: string) => (
      <MissingWorktreeBar
        summary={{ thread_id: thread, agent_state: "done" } as unknown as ThreadSummary}
        readStatus={false}
        git={git}
      />
    );
    const view = render(bar("th"));
    fireEvent.click(screen.getByRole("button", { name: "Restore now" }));
    expect(screen.getByRole("button", { name: "Restoring…" })).toBeTruthy();

    view.rerender(bar("other"));
    const other = screen.getByRole("button", { name: "Restore now" }) as HTMLButtonElement;
    expect(other.disabled).toBe(false);
    refuse(new Error("the disk is full"));
    await waitFor(() => expect(git.status).toHaveBeenCalledWith("th"));
    expect(screen.queryByRole("alert")).toBeNull();

    view.rerender(bar("th"));
    expect((await screen.findByRole("alert")).textContent).toBe("the disk is full");
    expect(screen.getByRole("button", { name: "Restore now" })).toBeTruthy();
    noteMissingWorktree("other", null);
  });

  it("makes a deleted branch again only at the commit it names", async () => {
    noteMissingWorktree("th", gone({ state: "branch_gone", commit: COMMIT }));
    const git = api();
    const { container } = show(git);
    expect(screen.getByText(/01234567, is still in the repository/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Recreate branch" }));
    await waitFor(() => expect(container.textContent).toBe(""));
    expect(git.restoreWorktree).toHaveBeenCalledWith("th", COMMIT);
  });

  it.each([
    [{ state: "branch_in_use", path: "/code/api" }, /checked out at \/code\/api/],
    [{ state: "branch_gone", commit: null }, /knows no commit/],
    [{ state: "blocked", reason: "its drive is away" }, /its drive is away\./],
  ] as Array<[WorktreeRestore, RegExp]>)(
    "offers a move when it cannot come back: %o",
    (restore, words) => {
      noteMissingWorktree("th", gone(restore));
      show(api());
      expect(screen.getByText(words)).toBeTruthy();
      expect(screen.queryByRole("button", { name: /Restore|Recreate/ })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Move to project…" }));
      expect(moved.ids).toEqual(["th"]);
    },
  );

  it("keeps a refusal beside the button, with what it now offers", async () => {
    noteMissingWorktree("th", gone({ state: "ready" }));
    const git = api({
      restoreWorktree: vi.fn(async () => {
        throw new Error("the branch is in use");
      }),
      status: vi.fn(async () => status(gone({ state: "branch_in_use", path: "/code/api" }))),
    });
    show(git);
    fireEvent.click(screen.getByRole("button", { name: "Restore now" }));
    expect(await screen.findByText(/checked out at \/code\/api/)).toBeTruthy();
    expect(screen.getByRole("alert").textContent).toBe("the branch is in use");
  });

  it("reads the status itself on a phone, never for a chat", async () => {
    const git = api({ status: vi.fn(async () => status(gone({ state: "ready" }))) });
    show(git, { chat: true }, true);
    expect(git.status).not.toHaveBeenCalled();
    cleanup();
    show(git, {}, true);
    expect(await screen.findByRole("button", { name: "Restore now" })).toBeTruthy();
  });
});
