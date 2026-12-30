// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GitPushTarget, GitThreadStatus, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const request = vi.hoisted(() => vi.fn());
const pushToast = vi.hoisted(() => vi.fn());
const openExternalUrl = vi.hoisted(() => vi.fn(async () => {}));

/** One client, as the app keeps. */
const client = vi.hoisted(() => ({
  request: (...args: unknown[]) => request(...args),
  workspaceUpdatesSupported: true,
}));
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  clientFor: () => client,
  onClientChange: () => () => {},
  onMachineReady: () => () => {},
  useApp: (select: (state: unknown) => unknown) => select({ focus: null }),
  pushToast,
}));
vi.mock("@/lib/platform/openExternal", () => ({ openExternalUrl }));

import { clearCommitDraft, gitThreadKey, OPEN_PR_TIMEOUT_MS } from "@/features/git-actions/store";
import { deliverWorkspaceUpdate } from "@/lib/client/workspaceUpdates";
import { formDrafts } from "@/lib/sideDrafts";

import { CreatePullRequestDialog, GitActionsDialog } from "./GitActionsDialog";

await ensureNamespaces(["dialogs", "pullRequests"]);

const STATUS: GitThreadStatus = {
  branch: "feature/widget",
  upstream: "origin/feature/widget",
  ahead: 2,
  behind: 1,
  staged: { count: 1, paths: ["src/widget.ts"], truncated: false },
  unstaged: { count: 2, paths: ["src/app.ts", "README.md"], truncated: false },
  untracked: { count: 0, paths: [], truncated: false },
  operation: null,
  default_branch: "main",
};

const THREAD = {
  thread_id: "th_1",
  host: "host_a",
  title: "Add the widget",
  workspace_path: "/work/widget",
  branch: "feature/widget",
} as unknown as ThreadSummary;

/** Where a thread's commit draft is kept. */
const draftOf = (id: string) => gitThreadKey({ ...THREAD, thread_id: id });

const REPO = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

function respond(handler: (body: { type: string; [key: string]: unknown }) => unknown) {
  request.mockImplementation(async (body: { type: string }) => handler(body));
}

function renderActions() {
  const onOpenChange = vi.fn();
  const view = render(<GitActionsDialog summary={THREAD} open onOpenChange={onOpenChange} />);
  return { ...view, onOpenChange };
}

/** A file's checkbox in one group of the panel. */
function box(group: string, path: string): HTMLInputElement {
  const list = screen.getByRole("list", { name: `${group} paths` });
  return within(list).getByRole("checkbox", { name: new RegExp(path) }) as HTMLInputElement;
}

describe("GitActionsDialog", () => {
  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    clearCommitDraft(draftOf("th_1"));
    clearCommitDraft(draftOf("th_2"));
  });

  afterEach(cleanup);

  it("shows the real branch, upstream and change counts", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    expect(await screen.findByText("feature/widget")).toBeTruthy();
    expect(screen.getByText(/Tracking origin\/feature\/widget/)).toBeTruthy();
    expect(screen.getByText(/2 ahead/)).toBeTruthy();
    expect(screen.getByText(/1 behind/)).toBeTruthy();
    expect(screen.getByRole("list", { name: "Staged paths" })).toBeTruthy();
    expect(screen.getByText("src/widget.ts")).toBeTruthy();
    expect(screen.getByText("src/app.ts")).toBeTruthy();
  });

  it("shows a git error in an alert instead of guessing", async () => {
    respond(() => {
      throw new Error("the workspace has a detached HEAD; check out a branch before committing");
    });
    renderActions();
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("detached HEAD");
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Generate" }).disabled).toBe(true);
  });

  it("Generate fills the message only and never commits", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "generate_git_commit_message") {
        expect(body.expect).toMatchObject({ branch: STATUS.branch });
        return { type: "generated_commit_message", message: "Add the widget\n\nIt helps." };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await waitFor(() =>
      expect((screen.getByLabelText("Commit message") as HTMLTextAreaElement).value).toBe(
        "Add the widget\n\nIt helps.",
      ),
    );
    expect(request.mock.calls.some(([body]) => body.type === "git_commit")).toBe(false);
    expect(request.mock.calls.some(([body]) => body.type === "git_push")).toBe(false);
  });

  it("leaves the message empty and explains when generation is off", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "generate_git_commit_message") {
        return { type: "generated_commit_message", message: "" };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await screen.findByText(/Generation is off/);
    expect((screen.getByLabelText("Commit message") as HTMLTextAreaElement).value).toBe("");
  });

  it("Generate with the mode off never clears a typed message", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "generate_git_commit_message") {
        return { type: "generated_commit_message", message: "" };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    const field = screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    fireEvent.change(field, { target: { value: "Mine, typed by hand" } });
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await screen.findByText(/Generation is off/);
    expect(field.value).toBe("Mine, typed by hand");
  });

  it("continues a one-click chain with the message written here", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      throw new Error(`unexpected ${body.type}`);
    });
    const run = vi.fn();
    render(
      <GitActionsDialog
        summary={THREAD}
        open
        onOpenChange={vi.fn()}
        chain={{ label: "Commit, push & PR", notice: "Write the message here.", run }}
      />,
    );
    await screen.findByText("feature/widget");
    expect(screen.getByText("Write the message here.")).toBeTruthy();
    // The chain stages everything, so the panel starts that way too.
    expect((screen.getByLabelText("Include unstaged changes") as HTMLInputElement).checked).toBe(
      true,
    );
    expect(screen.queryByRole("button", { name: "Commit" })).toBeNull();
    const primary = screen.getByRole("button", { name: "Commit, push & PR" });
    expect((primary as HTMLButtonElement).disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Commit message"), {
      target: { value: "  Add the widget  " },
    });
    fireEvent.click(primary);
    expect(run).toHaveBeenCalledWith("Add the widget", true, null, []);
    expect(request.mock.calls.some(([body]) => body.type === "git_commit")).toBe(false);
  });

  /** A daemon that says what a staged rename was called, so files can be chosen. */
  const CHOOSABLE: GitThreadStatus = {
    ...STATUS,
    staged: { count: 2, paths: ["src/widget.ts", "src/renamed.ts"], truncated: false },
    unstaged: { count: 2, paths: ["src/app.ts", "src/widget.ts"], truncated: false },
    untracked: { count: 1, paths: ["scratch.txt"], truncated: false },
    staged_renames: [{ from: "src/old.ts", to: "src/renamed.ts" }],
  };

  it("commits exactly the files left checked, and describes the same ones", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: CHOOSABLE };
      if (body.type === "generate_git_commit_message") {
        return { type: "generated_commit_message", message: "Widget" };
      }
      if (body.type === "git_commit") throw new Error("the hook failed");
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    // Only staged files are on offer until unstaged changes are included.
    expect(box("Staged", "src/widget.ts").checked).toBe(true);
    expect(box("Untracked", "scratch.txt").disabled).toBe(true);
    expect(box("Untracked", "scratch.txt").checked).toBe(false);
    fireEvent.click(screen.getByLabelText("Include unstaged changes"));
    expect(box("Untracked", "scratch.txt").checked).toBe(true);
    fireEvent.click(box("Untracked", "scratch.txt"));

    const chosen = ["src/widget.ts", "src/renamed.ts", "src/app.ts", "src/old.ts"];
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await waitFor(() =>
      expect((screen.getByLabelText("Commit message") as HTMLTextAreaElement).value).toBe("Widget"),
    );
    fireEvent.click(screen.getByRole("button", { name: "Commit" }));
    await screen.findByText("the hook failed");
    for (const type of ["generate_git_commit_message", "git_commit"]) {
      const sent = request.mock.calls.find(([body]) => body.type === type)?.[0];
      expect(sent).toMatchObject({ include_unstaged: true, paths: chosen });
    }
    // The failed commit and a refresh keep the choice.
    fireEvent.click(screen.getByRole("button", { name: "Refresh git status" }));
    await waitFor(() =>
      expect(request.mock.calls.filter(([body]) => body.type === "git_status")).toHaveLength(2),
    );
    expect(box("Untracked", "scratch.txt").checked).toBe(false);
  });

  it("says that a chosen file is committed whole, and needs at least one", async () => {
    respond(() => ({ type: "git_status", status: CHOOSABLE }));
    renderActions();
    await screen.findByText("feature/widget");
    expect(screen.getAllByText("partly staged")).toHaveLength(2);
    expect(screen.queryByText(/takes all its changes/)).toBeNull();
    fireEvent.change(screen.getByLabelText("Commit message"), { target: { value: "Widget" } });
    fireEvent.click(box("Staged", "src/renamed.ts"));
    expect(screen.getByText(/1 chosen file is partly staged/)).toBeTruthy();
    const commit = screen.getByRole("button", { name: "Commit" }) as HTMLButtonElement;
    expect(commit.disabled).toBe(false);
    fireEvent.click(box("Staged", "src/widget.ts"));
    expect(screen.getByText("Choose at least one file to commit.")).toBeTruthy();
    expect(commit.disabled).toBe(true);
  });

  it("never commits or describes a new file where a chosen rename took one away", async () => {
    const status: GitThreadStatus = {
      ...CHOOSABLE,
      untracked: { count: 1, paths: ["src/old.ts"], truncated: false },
    };
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status };
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    const field = screen.getByLabelText("Commit message");
    const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;
    fireEvent.change(field, { target: { value: "Rename" } });
    fireEvent.click(screen.getByLabelText("Include unstaged changes"));
    expect(button("Commit").disabled).toBe(false);

    fireEvent.click(box("Untracked", "src/old.ts"));
    expect(screen.getByText(/cannot be committed without src\/old.ts/)).toBeTruthy();
    for (const name of ["Commit", "Commit & push", "Generate"]) {
      expect(button(name).disabled).toBe(true);
    }
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    expect(request.mock.calls.some(([body]) => body.type !== "git_status")).toBe(false);

    // Without the rename there is nothing to mix up.
    fireEvent.click(box("Staged", "src/renamed.ts"));
    expect(screen.queryByText(/A new file is at/)).toBeNull();
    expect(button("Commit").disabled).toBe(false);
  });

  describe("a message that is still being generated", () => {
    /** Answers to Generate, given by hand in the order they were asked for. */
    let answers: ((message: string) => void)[];
    const field = () => screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    const panel = (open: boolean) => (
      <GitActionsDialog summary={THREAD} open={open} onOpenChange={() => {}} />
    );
    const answer = async (index: number, message: string) => {
      const reply = answers[index];
      if (!reply) throw new Error(`Generate ${index} was never asked for`);
      await act(async () => reply(message));
    };

    beforeEach(() => {
      answers = [];
      respond((body) => {
        if (body.type === "git_status") return { type: "git_status", status: STATUS };
        if (body.type === "generate_git_commit_message") {
          return new Promise((resolve) => {
            answers.push((message) => resolve({ type: "generated_commit_message", message }));
          });
        }
        if (body.type === "git_commit") {
          return {
            type: "git_committed",
            result: { commit: "abc", short_commit: "abc", subject: "Mine", status: STATUS },
          };
        }
        throw new Error(`unexpected ${body.type}`);
      });
    });

    const generate = async () => {
      const asked = answers.length;
      const button = screen.getByRole("button", { name: "Generate" }) as HTMLButtonElement;
      await waitFor(() => expect(button.disabled).toBe(false));
      fireEvent.click(button);
      await waitFor(() => expect(answers).toHaveLength(asked + 1));
    };

    it("does not replace what was typed after the panel reopened", async () => {
      const view = render(panel(true));
      await screen.findByText("feature/widget");
      await generate();
      view.rerender(panel(false));
      view.rerender(panel(true));
      fireEvent.change(field(), { target: { value: "Typed since" } });
      await answer(0, "Late");
      expect(field().value).toBe("Typed since");
    });

    it("does not come back after a commit", async () => {
      render(panel(true));
      await screen.findByText("feature/widget");
      fireEvent.change(field(), { target: { value: "Mine" } });
      await generate();
      fireEvent.click(screen.getByRole("button", { name: "Commit" }));
      await waitFor(() => expect(field().value).toBe(""));
      await answer(0, "Late");
      expect(field().value).toBe("");
    });

    it("gives way to a newer one, and still arrives when nothing did", async () => {
      const view = render(panel(true));
      await screen.findByText("feature/widget");
      await generate();
      view.rerender(panel(false));
      view.rerender(panel(true));
      await generate();
      await answer(0, "First");
      expect(field().value).toBe("");
      expect(screen.getByRole("button", { name: "Generating…" })).toBeTruthy();
      view.rerender(panel(false));
      await answer(1, "Second");
      view.rerender(panel(true));
      expect(field().value).toBe("Second");
    });
  });

  it("offers no choice from a list that leaves files out, or to an older daemon", async () => {
    let status: GitThreadStatus = {
      ...CHOOSABLE,
      untracked: { count: 400, paths: ["scratch.txt"], truncated: true },
    };
    respond(() => ({ type: "git_status", status }));
    renderActions();
    await screen.findByText("feature/widget");
    // The new files matter once they are on offer.
    fireEvent.click(screen.getByLabelText("Include unstaged changes"));
    expect(await screen.findByText(/Too many changes to choose/)).toBeTruthy();
    expect(screen.queryByRole("checkbox", { name: /scratch/ })).toBeNull();
    status = STATUS;
    fireEvent.click(screen.getByRole("button", { name: "Refresh git status" }));
    await waitFor(() => expect(screen.queryByText(/Too many changes to choose/)).toBeNull());
    expect(screen.queryByRole("checkbox", { name: /widget/ })).toBeNull();
  });

  it("keeps a typed message when the panel closes, for its own thread only", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "git_commit") {
        return {
          type: "git_committed",
          result: { commit: "abc", short_commit: "abc", subject: "Mine", status: STATUS },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const panel = (thread: ThreadSummary, open: boolean) => (
      <GitActionsDialog summary={thread} open={open} onOpenChange={() => {}} />
    );
    const other = { ...THREAD, thread_id: "th_2" } as ThreadSummary;
    const field = () => screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    const view = render(panel(THREAD, true));
    await screen.findByText("feature/widget");
    fireEvent.change(field(), { target: { value: "Mine" } });
    view.rerender(panel(THREAD, false));
    view.rerender(panel(other, true));
    expect(field().value).toBe("");
    view.rerender(panel(THREAD, true));
    expect(field().value).toBe("Mine");
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Commit" }).hasAttribute("disabled")).toBe(false),
    );
    fireEvent.click(screen.getByRole("button", { name: "Commit" }));
    await waitFor(() => expect(field().value).toBe(""));
  });

  it("uses the live status: a detached HEAD disables push and the PR dialog", async () => {
    respond((body) => {
      if (body.type === "git_status") {
        return {
          type: "git_status",
          status: {
            ...STATUS,
            branch: null,
            upstream: null,
            ahead: 0,
            behind: 0,
          },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText(/detached HEAD/);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Generate" }).disabled).toBe(true);
    // The thread's old branch name is not shown as if it were checked out.
    expect(screen.queryByText("feature/widget")).toBeNull();
    expect((screen.getByRole("button", { name: "Push" }) as HTMLButtonElement).disabled).toBe(true);
    expect(
      (screen.getByRole("button", { name: /Create pull request/ }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("shows the live branch once the status has loaded", async () => {
    respond((body) => {
      if (body.type === "git_status") {
        return { type: "git_status", status: { ...STATUS, branch: "release/2" } };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    expect(await screen.findByText("release/2")).toBeTruthy();
    expect(screen.queryByText("feature/widget")).toBeNull();
  });

  it("keeps one busy state on Commit & push through the commit and the push", async () => {
    const pending: {
      commit: ((value: unknown) => void) | null;
      push: ((value: unknown) => void) | null;
    } = { commit: null, push: null };
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "git_commit") {
        return new Promise((resolve) => {
          pending.commit = resolve;
        });
      }
      if (body.type === "git_push") {
        return new Promise((resolve) => {
          pending.push = resolve;
        });
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    fireEvent.change(screen.getByLabelText("Commit message"), {
      target: { value: "Add the widget" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Commit & push" }));

    const busy = await screen.findByRole("button", { name: "Committing & pushing…" });
    expect((busy as HTMLButtonElement).disabled).toBe(true);
    await waitFor(() => expect(pending.commit).not.toBeNull());
    pending.commit?.({
      type: "git_committed",
      result: {
        commit: "c".repeat(40),
        short_commit: "ccccccc",
        subject: "Add the widget",
        status: STATUS,
      },
    });

    await waitFor(() => expect(pending.push).not.toBeNull());
    expect(
      (screen.getByRole("button", { name: "Committing & pushing…" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    pending.push?.({
      type: "git_pushed",
      result: { branch: "feature/widget", upstream: "origin/feature/widget", status: STATUS },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Commit & push" })).toBeTruthy());
    // The reply keeps the protocol 1 key `upstream`; the toast names the
    // remote branch the push wrote rather than showing "undefined".
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Pushed feature/widget to origin/feature/widget." }),
    );
  });

  it("commits with the keyboard shortcut and refreshes the counts", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "git_commit") {
        expect(body.message).toBe("Add the widget");
        expect(body.include_unstaged).toBe(false);
        return {
          type: "git_committed",
          result: {
            commit: "a".repeat(40),
            short_commit: "aaaaaaa",
            subject: "Add the widget",
            status: { ...STATUS, staged: { count: 0, paths: [], truncated: false } },
          },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    const field = screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    fireEvent.change(field, { target: { value: "Add the widget" } });
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(request.mock.calls.some(([body]) => body.type === "git_commit")).toBe(true),
    );
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    expect((screen.getByLabelText("Commit message") as HTMLTextAreaElement).value).toBe("");
  });

  it("Include unstaged is a real checkbox that reaches the request", async () => {
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: STATUS };
      if (body.type === "git_commit") {
        expect(body.include_unstaged).toBe(true);
        return {
          type: "git_committed",
          result: {
            commit: "b".repeat(40),
            short_commit: "bbbbbbb",
            subject: "Add all",
            status: STATUS,
          },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    renderActions();
    await screen.findByText("feature/widget");
    const checkbox = screen.getByRole("checkbox", { name: /Include unstaged changes/ });
    fireEvent.click(checkbox);
    fireEvent.change(screen.getByLabelText("Commit message"), {
      target: { value: "Add all" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Commit$/ }));
    await waitFor(() =>
      expect(request.mock.calls.some(([body]) => body.type === "git_commit")).toBe(true),
    );
  });
});

describe("what the panel sends is what it shows", () => {
  const SEEN = "a".repeat(40);
  const MADE = "b".repeat(40);
  const LATER = "c".repeat(40);
  const AT: GitThreadStatus = {
    ...STATUS,
    head_commit: SEEN,
    push_target: {
      remote: "origin",
      url: "https://github.com/acme/widget.git",
      repo: null,
      branch: "feature/widget",
      remote_branch_exists: true,
      ahead: 2,
      behind: 0,
      default_branch: "main",
      ahead_of_default: 2,
    },
  };
  let now: GitThreadStatus;
  const push = vi.fn();

  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    clearCommitDraft(draftOf("th_1"));
    now = AT;
    push.mockReset().mockImplementation(() => ({ status: now }));
    respond((body) => {
      if (body.type === "git_status") return { type: "git_status", status: now };
      if (body.type === "generate_git_commit_message") {
        return { type: "generated_commit_message", message: "Mine" };
      }
      if (body.type === "git_commit") {
        now = { ...now, head_commit: MADE, staged: { count: 0, paths: [], truncated: false } };
        const result = { commit: MADE, short_commit: "bbbbbbb", subject: "s", status: now };
        return { type: "git_committed", result };
      }
      if (body.type === "git_push") {
        const result = { branch: "feature/widget", upstream: "origin/feature/widget" };
        return { type: "git_pushed", result: { ...result, ...push() } };
      }
      throw new Error(`unexpected ${body.type}`);
    });
  });
  afterEach(cleanup);

  const sent = (type: string) =>
    request.mock.calls.map(([body]) => body).filter((body) => body.type === type);
  const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;
  const changed = () =>
    act(async () => {
      deliverWorkspaceUpdate(client, { kind: "git_status_changed", workspace: "/work/widget" });
    });
  async function shown() {
    renderActions();
    await screen.findByText("src/widget.ts");
    fireEvent.change(screen.getByLabelText("Commit message"), { target: { value: "Mine" } });
  }

  it("pins the commit to what was shown, and the push to the commit it made", async () => {
    await shown();
    fireEvent.click(button("Commit & push"));
    await waitFor(() => expect(sent("git_push")).toHaveLength(1));
    const place = {
      branch: "feature/widget",
      push_remote: "origin",
      push_url: "https://github.com/acme/widget.git",
    };
    expect(sent("git_commit")[0].expect).toEqual({ head_commit: SEEN, ...place });
    expect(sent("git_push")[0].expect).toEqual({ head_commit: MADE, ...place });
  });

  it("holds everything when another commit came in, until the person looks again", async () => {
    await shown();
    now = {
      ...AT,
      head_commit: LATER,
      staged: { count: 1, paths: ["other.ts"], truncated: false },
    };
    await changed();
    await screen.findByText(/another latest commit now/);
    // What was looked at is still there, and nothing goes out for it.
    expect(screen.getByText("src/widget.ts")).toBeTruthy();
    for (const name of ["Commit", "Commit & push", "Push", "Create pull request…", "Generate"]) {
      expect(button(name).disabled).toBe(true);
    }
    const field = screen.getByLabelText("Commit message");
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    expect(sent("git_commit")).toEqual([]);

    fireEvent.click(button("Look again"));
    await screen.findByText("other.ts");
    await waitFor(() => expect(button("Commit").disabled).toBe(false));
    expect((field as HTMLTextAreaElement).value).toBe("Mine");
    fireEvent.click(button("Commit"));
    await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
    expect(sent("git_commit")[0].expect.head_commit).toBe(LATER);
  });

  it("takes changed files of the same commit without a word", async () => {
    await shown();
    now = { ...AT, staged: { count: 1, paths: ["other.ts"], truncated: false } };
    await changed();
    await screen.findByText("other.ts");
    expect(screen.queryByRole("button", { name: "Look again" })).toBeNull();
    expect(button("Commit").disabled).toBe(false);
  });

  it("goes on with a chain only from the commit it was decided from", async () => {
    now = { ...AT, head_commit: LATER };
    const run = vi.fn();
    const onSeen = vi.fn();
    render(
      <GitActionsDialog
        summary={THREAD}
        open
        onOpenChange={vi.fn()}
        chain={{ label: "Commit, push & PR", status: AT, onSeen, run }}
      />,
    );
    await screen.findByText(/another latest commit now/);
    fireEvent.change(screen.getByLabelText("Commit message"), { target: { value: "Mine" } });
    expect(button("Commit, push & PR").disabled).toBe(true);
    fireEvent.click(button("Look again"));
    expect(onSeen).toHaveBeenCalledWith(now);
    expect(run).not.toHaveBeenCalled();
  });

  it("keeps the last known changes after a push whose status could not be read", async () => {
    const EMPTY_SET = { count: 0, paths: [], truncated: false };
    push.mockImplementation(() => {
      const { head_commit: _, ...unread } = AT;
      return {
        status_unavailable: true,
        status: { ...unread, staged: EMPTY_SET, unstaged: EMPTY_SET, untracked: EMPTY_SET },
      };
    });
    await shown();
    let readable = false;
    const answer = request.getMockImplementation() as (body: unknown) => Promise<unknown>;
    request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "git_status" && !readable) throw new Error("git timed out");
      return answer(body);
    });
    fireEvent.click(button("Push"));
    await screen.findByText(/This is from before the push/);
    expect(screen.getByText("src/widget.ts")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ variant: "success" }));
    // It landed: it cannot be sent a second time from here.
    expect(button("Push").disabled).toBe(true);

    readable = true;
    fireEvent.click(button("Refresh git status"));
    await waitFor(() => expect(screen.queryByText(/This is from before the push/)).toBeNull());
    expect(button("Push").disabled).toBe(false);
    expect(sent("git_push")).toHaveLength(1);
  });

  it.each([
    [
      "an amended commit",
      { head_commit: LATER },
      "feature/widget · aaaaaaa → origin",
      "feature/widget · ccccccc → origin",
    ],
    [
      "another push address",
      { push_target: { ...(AT.push_target as object), url: "git@public:acme/widget.git" } },
      "→ origin (https://github.com/acme/widget.git)",
      "→ origin (git@public:acme/widget.git)",
    ],
  ])("shows %s beside what it was until the next press", async (_what, change, was, is) => {
    await shown();
    now = { ...AT, ...change } as GitThreadStatus;
    await changed();
    fireEvent.click(await screen.findByRole("button", { name: "Look again" }));
    await waitFor(() => expect(button("Push").disabled).toBe(false));
    // The counts and files are the same: only this says what is different.
    expect(screen.getByText(/^Before:/).textContent).toContain(was);
    expect(screen.getByText(/^Now:/).textContent).toContain(is);
    fireEvent.click(button("Push"));
    await waitFor(() => expect(screen.queryByText(/^Before:/)).toBeNull());
  });

  it("says that a remote with several addresses is not confirmed, never that there is none", async () => {
    const { push_target: _, ...nowhere } = AT;
    now = { ...nowhere, remote_count: 1 };
    await shown();
    expect(screen.getByText(/could not confirm the one address/)).toBeTruthy();
    expect(screen.queryByText(/has no remote/)).toBeNull();
    expect(button("Push").disabled).toBe(true);
  });

  it("keeps long addresses, before and now, in a room of their own", async () => {
    await shown();
    const url = `https://git.example.com/${"a-very-long-group/".repeat(12)}widget.git`;
    now = { ...AT, push_target: { ...(AT.push_target as GitPushTarget), url } };
    await changed();
    const note = (await screen.findByText(/^Now:/)).closest(".q-git-notes");
    expect(note?.querySelector("button")?.textContent).toBe("Look again");
    // Beside the files, which are still there, and limited in height.
    expect(note?.contains(screen.getByText("src/widget.ts"))).toBe(false);
    const css = readFileSync("src/styles/projectDialogs.css", "utf8");
    const rule = /\.q-git-notes \{([^}]*)\}/.exec(css)?.[1];
    expect(rule).toMatch(/max-height: \d+px/);
    expect(rule).toMatch(/overflow: auto/);
  });

  it("pushes and opens nothing while the daemon cannot say where to", async () => {
    const { push_target: _, ...nowhere } = AT;
    now = { ...nowhere, remote_count: 2 };
    await shown();
    expect(screen.getByText(/rein does not guess where a push goes/)).toBeTruthy();
    expect(screen.getByText("git config remote.pushDefault <remote>")).toBeTruthy();
    for (const name of ["Push", "Commit & push", "Create pull request…"]) {
      expect(button(name).disabled).toBe(true);
    }
    // A commit goes nowhere.
    fireEvent.click(button("Commit"));
    await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
    expect(sent("git_push")).toEqual([]);
  });

  it("leaves a file out only on the branch where it was unchecked", async () => {
    const list = (...paths: string[]) => ({ count: paths.length, paths, truncated: false });
    now = { ...AT, staged: list("a.ts", "b.ts"), unstaged: list(), staged_renames: [] };
    renderActions();
    await screen.findByText("a.ts");
    fireEvent.click(box("Staged", "a.ts"));
    expect(box("Staged", "a.ts").checked).toBe(false);

    // A read that fails, and one with no branch checked out, say nothing about it.
    request.mockRejectedValueOnce(new Error("git timed out"));
    fireEvent.click(button("Refresh git status"));
    await screen.findByText("git timed out");
    const main = now;
    now = { ...main, branch: null };
    fireEvent.click(button("Refresh git status"));
    await screen.findByText(/detached HEAD/);
    now = main;
    fireEvent.click(button("Refresh git status"));
    await waitFor(() => expect(button("Push").disabled).toBe(false));
    expect(box("Staged", "a.ts").checked).toBe(false);

    // Another branch, switched outside rein: the same path is another change.
    now = { ...main, branch: "other", head_commit: LATER };
    await changed();
    await screen.findByText(/on another branch now/);
    expect(box("Staged", "a.ts").checked).toBe(false);
    fireEvent.click(button("Look again"));
    await waitFor(() => expect(box("Staged", "a.ts").checked).toBe(true));
    fireEvent.change(screen.getByLabelText("Commit message"), { target: { value: "Mine" } });
    await waitFor(() => expect(button("Commit").disabled).toBe(false));
    fireEvent.click(button("Commit"));
    await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
    expect(sent("git_commit")[0].paths).toBeNull();
  });

  describe("a file left out while the list is cut short", () => {
    const list = (...paths: string[]) => ({ count: paths.length, paths, truncated: false });
    const cut = (...paths: string[]) => ({ count: 400, paths, truncated: true });
    /** The panel with `private.env` unticked, before the agent's many new files arrive. */
    async function without(more: Partial<GitThreadStatus>) {
      now = {
        ...AT,
        staged: list("src/widget.ts", "private.env"),
        unstaged: list(),
        staged_renames: [],
      };
      await shown();
      fireEvent.click(box("Staged", "private.env"));
      now = { ...now, ...more };
      await changed();
    }

    it("does not generate for a new whole-file warning that arrived during the press", async () => {
      await without({});
      const generate = button("Generate");
      expect(generate.disabled).toBe(false);
      fireEvent.keyDown(generate, { key: " " });
      now = { ...now, unstaged: list("src/widget.ts") };
      await changed();
      await screen.findByText(/1 chosen file is partly staged/);
      expect(generate.disabled).toBe(false);
      fireEvent.keyUp(generate, { key: " " });
      fireEvent.click(generate);
      expect(sent("generate_git_commit_message")).toEqual([]);
      fireEvent.click(generate);
      await waitFor(() => expect(sent("generate_git_commit_message")).toHaveLength(1));
    });

    it("stays out of the staged files, which are all there", async () => {
      await without({ untracked: cut("a.txt") });
      await screen.findByText("a.txt");
      expect(box("Staged", "private.env").checked).toBe(false);
      fireEvent.click(button("Commit"));
      await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
      expect(sent("git_commit")[0]).toMatchObject({ paths: ["src/widget.ts"], whole: [] });
    });

    it("protects every staged path when the excluded file is now only unstaged", async () => {
      await without({ staged: list("src/widget.ts"), unstaged: list("private.env") });
      await waitFor(() => expect(box("Unstaged", "private.env").disabled).toBe(true));
      fireEvent.click(button("Generate"));
      await waitFor(() => expect(sent("generate_git_commit_message")).toHaveLength(1));
      expect(sent("generate_git_commit_message")[0]).toMatchObject({
        paths: ["src/widget.ts"],
        whole: [],
      });
      fireEvent.click(button("Commit & push"));
      await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
      expect(sent("git_commit")[0]).toMatchObject({ paths: ["src/widget.ts"], whole: [] });
    });

    it("holds the commit and Generate where it cannot, and goes back to the staged files", async () => {
      await without({ untracked: cut("a.txt") });
      await screen.findByText("a.txt");
      fireEvent.click(screen.getByLabelText("Include unstaged changes"));
      await screen.findByText(/You left out private\.env/);
      for (const name of ["Commit", "Commit & push", "Generate"]) {
        expect(button(name).disabled).toBe(true);
      }
      fireEvent.keyDown(screen.getByLabelText("Commit message"), { key: "Enter", ctrlKey: true });
      expect(sent("git_commit")).toEqual([]);

      fireEvent.click(button("Only staged files"));
      expect(screen.queryByText(/You left out/)).toBeNull();
      expect(box("Staged", "private.env").checked).toBe(false);
      expect(button("Commit").disabled).toBe(false);
    });

    it("says what is in the way when files can be chosen, and how to go on", async () => {
      // Only a part of the other file is staged, and by name all of it would go along.
      await without({
        staged: list("src/widget.ts"),
        unstaged: list("src/widget.ts", "private.env"),
      });
      await screen.findByText(/You left out private\.env, but rein cannot name the other files/);
      expect(screen.queryByText(/cannot be chosen one by one/)).toBeNull();
      expect(button("Commit").disabled).toBe(true);
      fireEvent.click(button("Leave nothing out"));
      expect(screen.queryByText(/You left out/)).toBeNull();
      expect(button("Commit").disabled).toBe(false);
    });

    it("takes everything only when somebody says so", async () => {
      await without({ staged: cut("src/widget.ts") });
      await screen.findByText(/You left out private\.env/);
      // The staged files are not all there either.
      expect(screen.queryByRole("button", { name: "Only staged files" })).toBeNull();
      expect(button("Commit").disabled).toBe(true);
      fireEvent.click(button("Take every file"));
      expect(button("Commit").disabled).toBe(false);
      fireEvent.click(button("Commit"));
      await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
      expect(sent("git_commit")[0].paths).toBeNull();
    });

    it("says that it is in the commit again on another branch", async () => {
      await without({ branch: "other", head_commit: LATER });
      fireEvent.click(await screen.findByRole("button", { name: "Look again" }));
      await screen.findByText(/in the commit again on this one: private\.env/);
      expect(box("Staged", "private.env").checked).toBe(true);
    });
  });

  it("opens no pull request for another checkout after an answer that got lost", async () => {
    now = {
      ...AT,
      push_target: { ...(AT.push_target as GitPushTarget), repo: REPO as GitPushTarget["repo"] },
    };
    const answer = request.getMockImplementation() as (body: unknown) => Promise<unknown>;
    request.mockImplementation(async (body: { type: string }) => {
      if (body.type !== "forge_open_pr") return answer(body);
      now = { ...now, branch: "other", head_commit: LATER };
      throw new Error("the connection closed: request timed out");
    });
    await shown();
    fireEvent.click(button("Create pull request…"));
    const title = await screen.findByLabelText<HTMLInputElement>("Pull request title");
    fireEvent.change(title, { target: { value: "For the widget" } });
    const open = button("Open pull request");
    await waitFor(() => expect(open.disabled).toBe(false));
    fireEvent.click(open);
    // Said in this dialog and in the panel behind it.
    await waitFor(() => screen.getAllByText(/on another branch now/));
    expect(title.value).toBe("For the widget");
    fireEvent.click(open);
    expect(sent("forge_open_pr")).toHaveLength(1);
    expect(open.disabled || open.getAttribute("aria-disabled") === "true").toBe(true);
  });

  it("does not take another checkout for its own after a commit whose answer got lost", async () => {
    const answer = request.getMockImplementation() as (body: unknown) => Promise<unknown>;
    request.mockImplementation(async (body: { type: string }) => {
      if (body.type !== "git_commit") return answer(body);
      now = { ...now, head_commit: LATER };
      throw new Error("request timed out");
    });
    await shown();
    fireEvent.click(button("Commit"));
    await screen.findByText(/another latest commit now/);
    expect(button("Commit").disabled).toBe(true);
  });

  it("keeps a message written while the commit before it ran", async () => {
    let land: () => void = () => undefined;
    const landed = new Promise<void>((resolve) => {
      land = resolve;
    });
    const answer = request.getMockImplementation() as (body: unknown) => Promise<unknown>;
    request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "git_commit") await landed;
      return answer(body);
    });
    await shown();
    const field = screen.getByLabelText("Commit message") as HTMLTextAreaElement;
    fireEvent.click(button("Commit"));
    await waitFor(() => expect(sent("git_commit")).toHaveLength(1));
    fireEvent.change(field, { target: { value: "The next one" } });
    await act(async () => land());
    await waitFor(() => expect(pushToast).toHaveBeenCalled());
    expect(field.value).toBe("The next one");
  });

  it("pins nothing it was not told by an older daemon", async () => {
    now = STATUS;
    await shown();
    fireEvent.click(button("Push"));
    await waitFor(() => expect(sent("git_push")).toHaveLength(1));
    expect(sent("git_push")[0].expect).toEqual({
      branch: "feature/widget",
      push_remote: null,
      push_url: null,
    });
  });
});

describe("CreatePullRequestDialog", () => {
  const written = ["pull-request", "host_a", "th_1"];

  beforeEach(() => {
    request.mockReset();
    pushToast.mockReset();
    formDrafts.write(written, null);
  });

  afterEach(cleanup);

  it("Generate fills title and body only; opening asks the forge", async () => {
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      if (body.type === "generate_pull_request_text") {
        expect(body.expect).toMatchObject({ branch: STATUS.branch });
        return {
          type: "generated_pull_request_text",
          title: "Add the widget",
          body: "This adds a widget.",
        };
      }
      if (body.type === "forge_open_pr") {
        expect(body.draft).toBe(true);
        expect(body.base).toBe("main");
        return {
          type: "forge_pr_opened",
          pr: { summary: { repo: REPO, number: 7, state: "draft", draft: true } },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const onOpenChange = vi.fn();
    render(
      <CreatePullRequestDialog summary={THREAD} status={STATUS} open onOpenChange={onOpenChange} />,
    );
    await screen.findByText(/acme\/widget/);
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await waitFor(() =>
      expect((screen.getByLabelText("Pull request title") as HTMLInputElement).value).toBe(
        "Add the widget",
      ),
    );
    expect((screen.getByLabelText("Pull request description") as HTMLTextAreaElement).value).toBe(
      "This adds a widget.",
    );
    expect(request.mock.calls.some(([body]) => body.type === "forge_open_pr")).toBe(false);

    fireEvent.click(screen.getByRole("checkbox", { name: /Open as a draft/ }));
    fireEvent.click(screen.getByRole("button", { name: "Open pull request" }));
    await waitFor(() =>
      expect(request.mock.calls.some(([body]) => body.type === "forge_open_pr")).toBe(true),
    );
    const openCall = request.mock.calls.find(([body]) => body.type === "forge_open_pr");
    expect(openCall?.[1]).toEqual({ timeoutMs: OPEN_PR_TIMEOUT_MS });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(pushToast).toHaveBeenCalledWith({
      title: "Opened acme/widget#7.",
      variant: "success",
    });
  });

  it("says when the request opened but not as the draft asked for", async () => {
    const url = "https://git.cafe/acme/widget/pull/7";
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      if (body.type === "forge_open_pr") {
        return {
          type: "forge_pr_opened",
          pr: {
            summary: {
              repo: { ...REPO, forge: "gitcafe", base_url: "https://git.cafe" },
              number: 7,
              state: "open",
              draft: false,
              web_url: url,
            },
          },
        };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const onOpenChange = vi.fn();
    const onPushed = vi.fn();
    render(
      <CreatePullRequestDialog
        summary={THREAD}
        status={STATUS}
        open
        onOpenChange={onOpenChange}
        onPushed={onPushed}
      />,
    );
    await screen.findByText(/acme\/widget/);
    fireEvent.click(screen.getByRole("checkbox", { name: /Open as a draft/ }));
    fireEvent.click(screen.getByRole("button", { name: "Open pull request" }));

    // It exists: the dialog closes and the git button looks again.
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(onPushed).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledTimes(1);
    const toast = pushToast.mock.calls[0]?.[0];
    expect(toast.variant).toBe("info");
    expect(toast.title).toContain("acme/widget#7");
    expect(toast.title).toContain("not as a draft");
    expect(toast.description).toContain("Do not create it again");
    expect(toast.description).toContain("GitCafe");
    toast.action.onClick();
    expect(openExternalUrl).toHaveBeenCalledWith(url);
    expect(request.mock.calls.filter(([body]) => body.type === "forge_open_pr")).toHaveLength(1);
  });

  it("seeds the fields on open only, not when the thread title changes", async () => {
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const onOpenChange = vi.fn();
    const { rerender } = render(
      <CreatePullRequestDialog summary={THREAD} status={STATUS} open onOpenChange={onOpenChange} />,
    );
    await screen.findByText(/acme\/widget/);
    fireEvent.change(screen.getByLabelText("Pull request title"), {
      target: { value: "Typed by me" },
    });

    rerender(
      <CreatePullRequestDialog
        summary={{ ...THREAD, title: "A generated title arrived" }}
        status={STATUS}
        open
        onOpenChange={onOpenChange}
      />,
    );
    expect((screen.getByLabelText("Pull request title") as HTMLInputElement).value).toBe(
      "Typed by me",
    );

    // The typed title is there again; an emptied one is seeded with the new title.
    rerender(
      <CreatePullRequestDialog
        summary={{ ...THREAD, title: "A generated title arrived" }}
        status={STATUS}
        open={false}
        onOpenChange={onOpenChange}
      />,
    );
    rerender(
      <CreatePullRequestDialog
        summary={{ ...THREAD, title: "A generated title arrived" }}
        status={STATUS}
        open
        onOpenChange={onOpenChange}
      />,
    );
    const title = async () =>
      ((await screen.findByLabelText("Pull request title")) as HTMLInputElement).value;
    expect(await title()).toBe("Typed by me");
    fireEvent.change(screen.getByLabelText("Pull request title"), { target: { value: "" } });
    cleanup();
    render(
      <CreatePullRequestDialog
        summary={{ ...THREAD, title: "A generated title arrived" }}
        status={STATUS}
        open
        onOpenChange={onOpenChange}
      />,
    );
    expect(await title()).toBe("A generated title arrived");
  });

  it("keeps what is typed while Generate works, and after a request that failed", async () => {
    let generated: (text: unknown) => void = () => undefined;
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      if (body.type === "generate_pull_request_text") {
        return new Promise((resolve) => {
          generated = resolve;
        });
      }
      throw new Error("the forge refused it");
    });
    const dialog = (
      <CreatePullRequestDialog summary={THREAD} status={STATUS} open onOpenChange={() => {}} />
    );
    const view = render(dialog);
    await screen.findByText(/acme\/widget/);
    fireEvent.click(screen.getByRole("button", { name: "Generate" }));
    await waitFor(() => expect(request).toHaveBeenCalledTimes(2));
    fireEvent.change(screen.getByLabelText("Pull request description"), {
      target: { value: "My own words" },
    });
    await act(async () =>
      generated({ type: "generated_pull_request_text", title: "A title", body: "Generated" }),
    );
    const value = (label: string) => (screen.getByLabelText(label) as HTMLInputElement).value;
    expect(value("Pull request title")).toBe("A title");
    expect(value("Pull request description")).toBe("My own words");

    // Another thread came on screen before the forge answered: the error is
    // said, and the words are there on the way back.
    fireEvent.click(screen.getByRole("button", { name: "Open pull request" }));
    view.unmount();
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ variant: "error", description: "the forge refused it" }),
      ),
    );
    render(dialog);
    expect(value("Pull request description")).toBe("My own words");
  });

  it("leaves a missing default branch empty and says what to do", async () => {
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    render(
      <CreatePullRequestDialog
        summary={THREAD}
        status={{ ...STATUS, default_branch: null }}
        open
        onOpenChange={vi.fn()}
      />,
    );
    await screen.findByText(/acme\/widget/);
    expect((screen.getByLabelText("Base branch") as HTMLInputElement).value).toBe("");
    expect(screen.getByText(/No default branch was detected/)).toBeTruthy();
    expect(
      (screen.getByRole("button", { name: "Open pull request" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("takes no detected remote for a branch the daemon knows no destination for", async () => {
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO, url: "u" }] };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    render(
      <CreatePullRequestDialog
        summary={THREAD}
        status={{ ...STATUS, head_commit: "a".repeat(40), remote_count: 2 }}
        open
        onOpenChange={vi.fn()}
      />,
    );
    await screen.findByText(/rein does not guess where a push goes/);
    const open = screen.getByRole("button", { name: "Open pull request" });
    expect((open as HTMLButtonElement).disabled).toBe(true);
    expect(request).not.toHaveBeenCalled();
  });

  it("opens nothing once what it was written for has moved, and keeps the text", async () => {
    const onLookAgain = vi.fn();
    const dialog = (moved: "commit" | null) => (
      <CreatePullRequestDialog
        summary={THREAD}
        status={{
          ...STATUS,
          head_commit: "a".repeat(40),
          push_target: {
            remote: "origin",
            url: "https://github.com/acme/widget.git",
            repo: REPO as GitPushTarget["repo"],
            branch: "feature/widget",
            remote_branch_exists: true,
            ahead: 2,
            behind: 0,
            default_branch: "main",
            ahead_of_default: 2,
          },
        }}
        moved={moved}
        onLookAgain={onLookAgain}
        open
        onOpenChange={vi.fn()}
      />
    );
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO, url: "u" }] };
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const view = render(dialog(null));
    const open = () => screen.getByRole("button", { name: "Open pull request" });
    await waitFor(() => expect((open() as HTMLButtonElement).disabled).toBe(false));
    const generate = () => screen.getByRole<HTMLButtonElement>("button", { name: "Generate" });
    expect(generate().disabled).toBe(false);
    view.rerender(dialog("commit"));
    await screen.findByText(/another latest commit now/);
    // It would send what is checked out by now to a model.
    expect(generate().disabled).toBe(true);
    fireEvent.click(open());
    expect(request.mock.calls.some(([body]) => body.type === "forge_open_pr")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Look again" }));
    expect(onLookAgain).toHaveBeenCalled();
    expect((screen.getByLabelText("Pull request title") as HTMLInputElement).value).toBe(
      "Add the widget",
    );
  });

  it("disables the submit while the request is in flight and opens one request", async () => {
    const pending: { open: ((value: unknown) => void) | null } = { open: null };
    respond((body) => {
      if (body.type === "forge_detect_repo") {
        return { type: "forge_repos", repos: [{ remote: "origin", repo: REPO }] };
      }
      if (body.type === "forge_open_pr") {
        return new Promise((resolve) => {
          pending.open = resolve;
        });
      }
      throw new Error(`unexpected ${body.type}`);
    });
    const onOpenChange = vi.fn();
    render(
      <CreatePullRequestDialog summary={THREAD} status={STATUS} open onOpenChange={onOpenChange} />,
    );
    await screen.findByText(/acme\/widget/);
    const submit = screen.getByRole("button", { name: "Open pull request" });
    fireEvent.click(submit);
    const opening = await screen.findByRole("button", { name: "Opening…" });
    expect((opening as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(opening);
    expect(request.mock.calls.filter(([body]) => body.type === "forge_open_pr")).toHaveLength(1);

    pending.open?.({
      type: "forge_pr_opened",
      pr: { summary: { repo: REPO, number: 7 } },
    });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(onOpenChange).toHaveBeenCalledTimes(1);
  });

  it("shows a missing forge remote instead of pretending one exists", async () => {
    respond((body) => {
      if (body.type === "forge_detect_repo") return { type: "forge_repos", repos: [] };
      throw new Error(`unexpected ${body.type}`);
    });
    render(
      <CreatePullRequestDialog summary={THREAD} status={STATUS} open onOpenChange={vi.fn()} />,
    );
    await screen.findByText(/No supported forge remote/);
    expect(
      (screen.getByRole("button", { name: "Open pull request" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    expect(
      request.mock.calls.every((call) => (call[0] as { type: string }).type !== "forge_open_pr"),
    ).toBe(true);
  });
});
