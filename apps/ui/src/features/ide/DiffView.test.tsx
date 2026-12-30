// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FsDiff, FsDiffFiles, ThreadId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import { expectSkeletonLoad } from "@/test/loading";

/** Counts lines drawn: every line that has text asks for its coloured runs. */
const drawn = vi.hoisted(() => ({ lines: 0 }));
vi.mock("./highlight", async (original) => {
  const actual = await original<typeof import("./highlight")>();
  return {
    ...actual,
    renderTokens: (...args: Parameters<typeof actual.renderTokens>) => {
      drawn.lines += 1;
      return actual.renderTokens(...args);
    },
  };
});

import { DiffView } from "./DiffView";
import { LINE_PAGE } from "./diffPages";
import {
  addReviewComment,
  deleteReviewComment,
  listReviewComments,
  resetReviewComments,
  sendCommentsToDraft,
} from "./reviewComments";
import { setHideWhitespace } from "./whitespace";

await ensureNamespaces(["ide"]);

const thread = "th_1" as ThreadId;

const diff: FsDiff = {
  path: "a.txt",
  against: { kind: "head" },
  label: "HEAD",
  before: "a\nb\n",
  after: "a\nB\n",
  binary: false,
  too_large: false,
  note: null,
};

const files: FsDiffFiles = {
  against: { kind: "base", base: "main" },
  label: "vs main",
  base: "main",
  merge_base: "abc",
  truncated: false,
  note: null,
  files: [
    {
      path: "a.txt",
      old_path: null,
      status: "modified",
      added: 1,
      removed: 1,
      binary: false,
      counts_omitted: false,
    },
    {
      path: "b.txt",
      old_path: "old-b.txt",
      status: "renamed",
      added: 2,
      removed: 0,
      binary: false,
      counts_omitted: false,
    },
  ],
};

function view(overrides: Partial<Parameters<typeof DiffView>[0]> = {}) {
  return (
    <DiffView
      path="a.txt"
      source="head"
      diff={diff}
      loading={false}
      error={null}
      changes={null}
      files={null}
      filesLoading={false}
      filesError={null}
      commits={null}
      host={null}
      harness={null}
      threadId={thread}
      scopeLabel="HEAD"
      changeTitle={null}
      onSelectFile={() => undefined}
      onOpenFile={() => undefined}
      onRevert={() => undefined}
      onSendComments={() => undefined}
      onCompareHead={() => undefined}
      onRefresh={() => undefined}
      {...overrides}
    />
  );
}

beforeEach(() => {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

afterEach(() => {
  cleanup();
  resetReviewComments();
});

describe("diff review", () => {
  it("adds, edits and deletes an inline comment from the keyboard", () => {
    render(view());
    const added = screen.getByRole("button", { name: /Line 2: B/ });

    // A row is a keyboard target: Enter opens the comment editor for it.
    fireEvent.keyDown(added, { key: "Enter" });
    const box = screen.getByLabelText("Review comment");
    fireEvent.change(box, { target: { value: "Use the injected clock here." } });
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));

    expect(screen.getByText("Use the injected clock here.")).toBeTruthy();
    expect(screen.getByText("1 comment")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const edit = screen.getByLabelText("Edit review comment");
    fireEvent.change(edit, { target: { value: "Reworded for the agent." } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByText("Reworded for the agent.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(screen.queryByText("Reworded for the agent.")).toBeNull();
    expect(screen.getByText("0 comments")).toBeTruthy();
  });

  it("extends a selection with Shift+Arrow and comments on the range", async () => {
    render(view());
    const first = screen.getByRole("button", { name: /Line 1: a/ });
    fireEvent.click(first);
    await waitFor(() => expect(first.getAttribute("aria-pressed")).toBe("true"));
    fireEvent.keyDown(first, { key: "ArrowDown", shiftKey: true });
    // The removed and added sides of the change are separate rows; extend to
    // the added line so the range covers new lines 1–2.
    const removed = screen.getByRole("button", { name: /Line 2: b/ });
    fireEvent.keyDown(removed, { key: "ArrowDown", shiftKey: true });
    const added = screen.getByRole("button", { name: /Line 2: B/ });
    await waitFor(() => expect(added.getAttribute("aria-pressed")).toBe("true"));
    fireEvent.keyDown(added, { key: "Enter" });
    expect(screen.getByLabelText(/lines 1–2/)).toBeTruthy();
  });

  it("sends the thread's pending comments and sends nothing itself", () => {
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "Keep the original name.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    const onSendComments = vi.fn();
    render(view({ onSendComments }));
    fireEvent.click(screen.getByRole("button", { name: "Send to agent" }));
    expect(onSendComments).toHaveBeenCalledTimes(1);
    const sent = onSendComments.mock.calls[0]?.[0] as Array<{ text: string }>;
    expect(sent).toHaveLength(1);
    expect(sent[0]?.text).toBe("Keep the original name.");
  });

  it("shows a branch's files and opens the chosen one", () => {
    const onSelectFile = vi.fn();
    render(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: "main" }, label: "vs main" },
        onSelectFile,
      }),
    );
    expect(screen.getByRole("complementary", { name: "Changed files" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "b.txt · renamed (was old-b.txt)" }));
    expect(onSelectFile).toHaveBeenCalledWith("b.txt");
  });

  it("shows the too-large state instead of a text diff", () => {
    render(view({ diff: { ...diff, too_large: true } }));
    expect(screen.getByText(/too large to diff/)).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
  });

  it("keeps the branch file list and comment bar beside a too-large file", () => {
    const onSelectFile = vi.fn();
    render(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: {
          ...diff,
          against: { kind: "base", base: "main" },
          label: "vs main",
          too_large: true,
        },
        onSelectFile,
      }),
    );
    expect(screen.getByRole("complementary", { name: "Changed files" })).toBeTruthy();
    expect(screen.getByText(/too large to diff/)).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
    // The source bar, the count and the send action are still usable.
    expect(screen.getByText("2 files")).toBeTruthy();
    expect(screen.getByText("0 comments")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Send to agent" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "b.txt · renamed (was old-b.txt)" }));
    expect(onSelectFile).toHaveBeenCalledWith("b.txt");
  });

  it("keeps the branch file list when the chosen file is binary", () => {
    render(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: "main" }, label: "vs main", binary: true },
      }),
    );
    expect(screen.getByRole("complementary", { name: "Changed files" })).toBeTruthy();
    expect(screen.getByText(/binary on at least one side/)).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
  });

  it("offers HEAD when a branch review has no base", () => {
    const onCompareHead = vi.fn();
    render(
      view({
        source: "branch",
        scopeLabel: null,
        diff: null,
        files: null,
        filesError: {
          code: "invalid_request",
          message: "No base branch: this repository has no remote default branch.",
          hint: null,
        },
        onCompareHead,
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Compare with HEAD" }));
    expect(onCompareHead).toHaveBeenCalledTimes(1);
  });

  it("keeps a comment from another diff source out of the lines", () => {
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "Written against the branch.",
      scope: "base:main",
      source: "branch",
      sourceLabel: "vs main",
    });
    render(view({ scopeLabel: "HEAD" }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).queryByText("Written against the branch.")).toBeNull();
    expect(screen.getByText("Written against the branch.")).toBeTruthy();
    expect(screen.getByText(/another diff source/)).toBeTruthy();
    expect(screen.getByText(/branch vs main/)).toBeTruthy();
  });

  it("keys a branch comment on the base the default resolved to", () => {
    const { rerender } = render(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: null }, label: "vs main" },
      }),
    );
    fireEvent.keyDown(screen.getByRole("button", { name: /Line 2: B/ }), { key: "Enter" });
    fireEvent.change(screen.getByLabelText("Review comment"), {
      target: { value: "Keep the base honest." },
    });
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));

    // `base: null` asks for the default; the file list resolved it to `main`,
    // and that resolved branch is what the comment belongs to.
    expect(listReviewComments(thread)[0]?.scope).toBe("base:main");

    // Picking `main` by name answers with `base: "main"`: one comparison, so
    // the comment stays inline.
    rerender(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: "main" }, label: "vs main" },
      }),
    );
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getByText("Keep the base honest.")).toBeTruthy();
  });

  it("draws a comment written against the picked base under the default one", () => {
    // The reverse order: the comment was written while `main` was picked by
    // name, then the pane asks for the default, which is that same branch.
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "Keep the base honest.",
      scope: "base:main",
      source: "branch",
      sourceLabel: "vs main",
    });
    render(
      view({
        source: "branch",
        files,
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: null }, label: "vs main" },
      }),
    );
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getByText("Keep the base honest.")).toBeTruthy();
  });

  it("keeps a comment with its turn when two turns share a label", () => {
    // UUIDv7 ids a moment apart share their first characters, and this mock
    // prints that prefix, so the two labels read the same. (The daemon prints
    // the trailing characters; a label is display text either way.) The turn
    // id, not the label, is what a comment belongs to.
    const label = "Turn 0192f0c1";
    const first = "0192f0c1-2345-7abc-8def-0123456789ab";
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "Written during the first turn.",
      scope: `turn:${thread}:${first}`,
      source: "agent",
      sourceLabel: label,
    });
    render(
      view({
        source: "agent",
        scopeLabel: label,
        diff: {
          ...diff,
          against: {
            kind: "agent_turn",
            thread_id: thread,
            turn_id: "0192f0c1-9876-7abc-8def-fedcba987654" as never,
          },
          label,
        },
      }),
    );
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).queryByText("Written during the first turn.")).toBeNull();
    expect(screen.getByText("Written during the first turn.")).toBeTruthy();
    expect(screen.getByText(/turn 0192f0c1/)).toBeTruthy();
  });

  it("marks a binary or unread file in the list instead of fake counts", () => {
    render(
      view({
        source: "branch",
        files: {
          ...files,
          files: [
            {
              path: "a.txt",
              old_path: null,
              status: "modified",
              added: 1,
              removed: 1,
              binary: true,
              counts_omitted: false,
            },
            {
              path: "b.txt",
              old_path: "old-b.txt",
              status: "renamed",
              added: 0,
              removed: 0,
              binary: false,
              counts_omitted: true,
            },
          ],
        },
        scopeLabel: "vs main",
        diff: { ...diff, against: { kind: "base", base: "main" }, label: "vs main" },
      }),
    );
    expect(screen.getByText("binary")).toBeTruthy();
    expect(screen.getByText("no counts")).toBeTruthy();
  });

  it("numbers the old and the new side in their own columns", () => {
    render(view({ diff: { ...diff, before: "a\nb\nc\n", after: "a\nB\nc\n" } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    const numbers = (name: RegExp) =>
      Array.from(within(lines).getByRole("button", { name }).querySelectorAll(".n")).map(
        (cell) => cell.textContent,
      );
    expect(numbers(/Line 2: b$/)).toEqual(["2", ""]);
    expect(numbers(/Line 2: B$/)).toEqual(["", "2"]);
    expect(numbers(/Line 3: c$/)).toEqual(["3", "3"]);
  });

  it("says a file has no changes instead of showing an empty pane", () => {
    render(view({ diff: { ...diff, before: "same\n", after: "same\n" } }));
    expect(screen.getByText("No changes: both sides read the same.")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
  });

  it("says a rename kept its lines", () => {
    render(
      view({
        source: "branch",
        path: "b.txt",
        files,
        scopeLabel: "vs main",
        diff: {
          ...diff,
          path: "b.txt",
          against: { kind: "base", base: "main" },
          label: "vs main",
          before: "kept\n",
          after: "kept\n",
        },
      }),
    );
    expect(screen.getByText("Renamed from old-b.txt with no changes to its lines.")).toBeTruthy();
  });

  it("names a line-ending change and shows only the lines that really changed", () => {
    render(view({ diff: { ...diff, before: "a\nb\n", after: "a\r\nB\r\n" } }));
    expect(screen.getByText(/Line endings changed from LF to CRLF/)).toBeTruthy();
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getAllByRole("button")).toHaveLength(3);
    expect(within(lines).getByRole("button", { name: "Line 1: a" })).toBeTruthy();
  });

  it("says once, in the body, when only the line endings changed", () => {
    render(view({ diff: { ...diff, before: "a\nb\n", after: "a\r\nb\r\n" } }));
    // The body explains the empty diff; the note above the lines is not repeated.
    expect(screen.getAllByText(/Line endings changed from LF to CRLF/)).toHaveLength(1);
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
  });

  it("does not hide a swap of line endings in a mixed file", () => {
    render(view({ diff: { ...diff, before: "first\r\nsecond\n", after: "first\nsecond\r\n" } }));
    expect(screen.getByText(/Line endings changed on 2 lines/)).toBeTruthy();
    expect(screen.queryByText("No changes: both sides read the same.")).toBeNull();
  });

  it("calls a deleted empty file deleted, not unchanged", () => {
    render(view({ diff: { ...diff, before: "", after: null } }));
    expect(screen.getByText("An empty file was deleted.")).toBeTruthy();
  });

  it("does not lend a Branch list's rename to an Uncommitted diff", () => {
    // The Branch list stays in state after switching sources; it describes
    // another comparison, so its rename must not label this one.
    render(
      view({
        source: "head",
        path: "b.txt",
        files,
        diff: { ...diff, path: "b.txt", before: "kept\n", after: "kept\n" },
      }),
    );
    expect(screen.getByText("No changes: both sides read the same.")).toBeTruthy();
    expect(screen.queryByText(/Renamed from old-b.txt/)).toBeNull();
    expect(screen.queryByText(/was old-b.txt/)).toBeNull();
  });

  it("marks the line that lost its final newline", () => {
    render(view({ diff: { ...diff, before: "a\nb\n", after: "a\nb" } }));
    expect(screen.getByText("No newline at end of file")).toBeTruthy();
    expect(screen.getByText("+1").closest(".q-diff-bar")).toBeTruthy();
  });

  it("counts the lines on screen, not a turn list read earlier", () => {
    render(
      view({
        source: "agent",
        diff: {
          ...diff,
          against: { kind: "agent_turn", thread_id: thread, turn_id: "turn_1" as never },
          label: "Turn 1",
          before: "a\n",
          after: "a\nb\nc\nd\n",
        },
        changes: {
          thread_id: thread,
          turn_id: "turn_1" as never,
          complete: true,
          note: null,
          // The agent added one line when the turn was listed; the file has
          // grown since, and the diff on screen shows three.
          files: [{ path: "a.txt", added: 1, removed: 0, before_etag: null, after_etag: null }],
        },
      }),
    );
    const bar = screen.getByText("Turn 1").closest(".q-diff-bar") as HTMLElement;
    expect(within(bar).getByText("+3")).toBeTruthy();
  });

  it("hides counts for a binary file that has none", () => {
    render(view({ diff: { ...diff, before: null, after: null, binary: true } }));
    expect(screen.getByText(/binary on at least one side/)).toBeTruthy();
    const bar = screen.getByText("HEAD").closest(".q-diff-bar") as HTMLElement;
    expect(within(bar).queryByText("+0")).toBeNull();
  });

  it("mounts a long diff a page at a time", () => {
    const total = LINE_PAGE + 500;
    const after = `${Array.from({ length: total }, (_, index) => `row ${index}`).join("\n")}\n`;
    render(view({ diff: { ...diff, before: null, after } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getAllByRole("button", { name: /^Line / })).toHaveLength(LINE_PAGE);
    fireEvent.click(screen.getByRole("button", { name: "Show more · 500 lines not shown" }));
    expect(within(lines).getAllByRole("button", { name: /^Line / })).toHaveLength(total);
    expect(screen.queryByRole("button", { name: /Show more/ })).toBeNull();
  });

  it("keeps a commented line mounted past the first page", () => {
    const total = LINE_PAGE + 10;
    const after = `${Array.from({ length: total }, (_, index) => `row ${index}`).join("\n")}\n`;
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: total,
      endLine: total,
      lines: [],
      text: "Far down the file.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    render(view({ diff: { ...diff, before: null, after } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getByText("Far down the file.")).toBeTruthy();
  });

  it("mounts a late comment's neighbourhood, not every row above it", () => {
    const total = 10_000;
    const after = `${Array.from({ length: total }, (_, index) => `row ${index}`).join("\n")}\n`;
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: total - 1,
      endLine: total - 1,
      lines: [],
      text: "Near the end.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    render(view({ diff: { ...diff, before: null, after } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    expect(within(lines).getByText("Near the end.")).toBeTruthy();
    const mounted = within(lines).getAllByRole("button", { name: /^Line / }).length;
    expect(mounted).toBeLessThan(LINE_PAGE + 100);
    // The stretch between the first page and the comment is one row.
    expect(
      within(lines).getByRole("button", {
        name: `Show more · ${(total - 1 - 21 - LINE_PAGE).toLocaleString("en")} lines not shown`,
      }),
    ).toBeTruthy();
  });

  it("never ends a page on a hunk header without its lines", () => {
    // Every change makes an 8-line hunk (3 context, removed, added, 3 context),
    // so the first page ends exactly where a new hunk starts.
    const before = Array.from({ length: 300 * 20 }, (_, index) => `line ${index}`);
    const after = before.map((line, index) => (index % 20 === 10 ? `${line} changed` : line));
    render(view({ diff: { ...diff, before: before.join("\n"), after: after.join("\n") } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    const more = lines.querySelector(".q-diff-more");
    expect(more).toBeTruthy();
    expect(more?.previousElementSibling?.classList.contains("hh")).toBe(false);
  });

  it("names an Uncommitted rename from the diff, in the reader's language", () => {
    render(
      view({
        path: "b.txt",
        diff: { ...diff, path: "b.txt", before: "x\n", after: "x\n", old_path: "a.txt" },
      }),
    );
    expect(screen.getByText(/· was a.txt/)).toBeTruthy();
    expect(screen.getByText("Renamed from a.txt with no changes to its lines.")).toBeTruthy();
  });

  it("names a rename's line-ending conversion as well as the rename", () => {
    render(
      view({
        source: "branch",
        path: "b.txt",
        files,
        scopeLabel: "vs main",
        diff: {
          ...diff,
          path: "b.txt",
          against: { kind: "base", base: "main" },
          label: "vs main",
          before: "kept\n",
          after: "kept\r\n",
          old_path: "old-b.txt",
        },
      }),
    );
    expect(screen.getByText("Renamed from old-b.txt with no changes to its lines.")).toBeTruthy();
    expect(screen.getByText(/Line endings changed from LF to CRLF/)).toBeTruthy();
  });

  it("does not call a turn's file added when its earlier version is unknown", () => {
    render(
      view({
        source: "agent",
        diff: {
          ...diff,
          against: { kind: "agent_turn", thread_id: thread, turn_id: "turn_1" as never },
          label: "Turn 1",
          before: null,
          after: "",
          baseline: "unavailable",
          note: "No pre-turn snapshot for this file.",
        },
      }),
    );
    expect(
      screen.getByText("There is no earlier version of this file to compare with."),
    ).toBeTruthy();
    expect(screen.queryByText("An empty file was added.")).toBeNull();
  });

  it("mounts one page per Show more click, from the gap clicked", () => {
    const total = 10_000;
    const after = `${Array.from({ length: total }, (_, index) => `row ${index}`).join("\n")}\n`;
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 9_000,
      endLine: 9_000,
      lines: [],
      text: "Late note.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    render(view({ diff: { ...diff, before: null, after } }));
    const lines = screen.getByRole("region", { name: "Diff lines" });
    const mounted = () => within(lines).getAllByRole("button", { name: /^Line / }).length;
    const before = mounted();
    const gaps = within(lines).getAllByRole("button", { name: /^Show more/ });
    expect(gaps).toHaveLength(2);
    // The gap below the comment's window: expanding it never mounts the
    // stretch above the comment.
    const below = gaps[1] as HTMLElement;
    const belowCount = Number((below.textContent ?? "").replace(/\D/g, ""));
    fireEvent.click(below);
    expect(mounted()).toBe(before + belowCount);
    expect(within(lines).getAllByRole("button", { name: /^Show more/ })).toHaveLength(1);
    // The gap above mounts one page from its start, not the whole stretch.
    fireEvent.click(within(lines).getByRole("button", { name: /^Show more/ }));
    expect(mounted()).toBe(before + belowCount + LINE_PAGE);
  });

  it("draws no rows and no counts for a turn's file with no earlier version", () => {
    render(
      view({
        source: "agent",
        diff: {
          ...diff,
          against: { kind: "agent_turn", thread_id: thread, turn_id: "turn_1" as never },
          label: "Turn 1",
          before: null,
          after: "line\n",
          baseline: "unavailable",
          note: "No pre-turn snapshot for this file.",
        },
      }),
    );
    expect(screen.queryByRole("region", { name: "Diff lines" })).toBeNull();
    expect(
      screen.getByText("There is no earlier version of this file to compare with."),
    ).toBeTruthy();
    const bar = screen.getByText("Turn 1").closest(".q-diff-bar") as HTMLElement;
    expect(within(bar).queryByText("+1")).toBeNull();
    // Said once, in the reader's language: the daemon's English note is not repeated.
    expect(screen.queryByText("No pre-turn snapshot for this file.")).toBeNull();
  });

  it("says there is no earlier version even for an oversized file", () => {
    render(
      view({
        source: "agent",
        diff: {
          ...diff,
          against: { kind: "agent_turn", thread_id: thread, turn_id: "turn_1" as never },
          label: "Turn 1",
          before: null,
          after: null,
          too_large: true,
          baseline: "unavailable",
          note: "No pre-turn snapshot for this file.",
        },
      }),
    );
    expect(
      screen.getAllByText("There is no earlier version of this file to compare with."),
    ).toHaveLength(1);
  });

  it("trusts a fresh diff over a stale list's rename", () => {
    // The list was read while b.txt was a rename of old-b.txt; the move was
    // undone since, and the daemon now reports b.txt as added.
    render(
      view({
        source: "branch",
        path: "b.txt",
        files,
        scopeLabel: "vs main",
        diff: {
          ...diff,
          path: "b.txt",
          against: { kind: "base", base: "main" },
          label: "vs main",
          before: null,
          after: "x\n",
          baseline: "absent",
        },
      }),
    );
    expect(screen.queryByText(/was old-b.txt/)).toBeNull();
  });
});

describe("what a key press draws again", () => {
  const long = `${Array.from({ length: 300 }, (_, index) => `row ${index}`).join("\n")}\n`;
  const show = () => render(view({ diff: { ...diff, before: null, after: long } }));
  const line = (number: number) =>
    screen.getByRole("button", { name: `Line ${number}: row ${number - 1}` });

  it("draws no line for a letter typed in a comment, new or saved", () => {
    show();
    fireEvent.keyDown(line(1), { key: "Enter" });
    const type = (label: string) => {
      const box = () => screen.getByLabelText<HTMLTextAreaElement>(label);
      drawn.lines = 0;
      for (let index = 1; index <= 20; index += 1) {
        fireEvent.change(box(), { target: { value: "x".repeat(index) } });
      }
      expect(box().value).toBe("x".repeat(20));
      expect(drawn.lines).toBe(0);
    };
    type("Review comment");
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));
    expect(listReviewComments(thread)[0]?.text).toBe("x".repeat(20));
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    type("Edit review comment");
  });

  it("draws only the line left and the line reached for an arrow key", () => {
    show();
    fireEvent.click(line(1));
    drawn.lines = 0;
    fireEvent.keyDown(line(1), { key: "ArrowDown" });
    expect(line(2).getAttribute("aria-pressed")).toBe("true");
    expect(line(1).getAttribute("aria-pressed")).toBe("false");
    expect(line(2).tabIndex).toBe(0);
    expect(drawn.lines).toBe(2);
  });
});

describe("a comment being written (ADR-260)", () => {
  const other: FsDiff = { ...diff, path: "b.txt" };
  const box = () => screen.queryByLabelText<HTMLTextAreaElement>("Review comment");
  const write = (text: string) => {
    fireEvent.keyDown(screen.getByRole("button", { name: /Line 2: B/ }), { key: "Enter" });
    fireEvent.change(box() as HTMLTextAreaElement, { target: { value: text } });
  };

  it("waits on its file and scope while another file, scope or page is open", () => {
    const pane = render(view());
    write("Half a thought");
    pane.rerender(view({ path: "b.txt", diff: other }));
    expect(box()).toBeNull();
    write("About b");
    pane.rerender(view({ diff: { ...diff, against: { kind: "commit", sha: "c1" } } }));
    expect(box()).toBeNull();
    pane.rerender(view());
    expect(box()?.value).toBe("Half a thought");
    pane.unmount();

    // Leaving the IDE keeps it too, and another thread never sees it.
    const again = render(view({ threadId: "th_2" as ThreadId }));
    expect(box()).toBeNull();
    again.rerender(view());
    expect(box()?.value).toBe("Half a thought");
    // Coming back is not opening the box: the focus stays where it was.
    expect(document.activeElement).not.toBe(box());
    again.rerender(view({ path: "b.txt", diff: other }));
    expect(box()?.value).toBe("About b");
  });

  it("is given up in its own box, not by Escape on a line, which closes an empty one", () => {
    render(view());
    const line = () => screen.getByRole("button", { name: /Line 2: B/ });
    write("Half a thought");
    fireEvent.keyDown(line(), { key: "Escape" });
    expect(box()?.value).toBe("Half a thought");
    fireEvent.change(box() as HTMLTextAreaElement, { target: { value: " " } });
    fireEvent.keyDown(line(), { key: "Escape" });
    expect(box()).toBeNull();
    write("Again");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(box()).toBeNull();
  });

  it("keeps the edit of a saved comment when the pane goes, and sends what it shows", () => {
    const pane = render(view());
    write("First words");
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByLabelText("Edit review comment"), {
      target: { value: "Better words" },
    });
    pane.unmount();
    render(view());
    expect(screen.getByLabelText<HTMLTextAreaElement>("Edit review comment").value).toBe(
      "Better words",
    );
    const sent = sendCommentsToDraft({
      host: "host_a",
      threadId: thread,
      comments: listReviewComments(thread),
      read: () => "",
      write: () => undefined,
      remove: deleteReviewComment,
    });
    expect(sent).toContain("Comment: Better words");
  });
});

describe("a comment on a file that holds a secret", () => {
  it("is marked so, by the name before a rename and by the whole file's text", () => {
    const key = `-----BEGIN ${"RSA"} PRIVATE KEY-----`;
    const cases: Array<[FsDiff, boolean]> = [
      [diff, false],
      [{ ...diff, old_path: "id_rsa" }, true],
      [{ ...diff, before: `a\nb\n${key}\n`, after: `a\nB\n${key}\n` }, true],
    ];
    for (const [shown, secret] of cases) {
      const pane = render(view({ diff: shown }));
      fireEvent.keyDown(screen.getByRole("button", { name: /Line 2: B/ }), { key: "Enter" });
      fireEvent.change(screen.getByLabelText("Review comment"), { target: { value: "Why?" } });
      fireEvent.click(screen.getByRole("button", { name: "Add comment" }));
      const [comment] = listReviewComments(thread);
      expect(comment?.secret === true).toBe(secret);
      deleteReviewComment(comment?.id ?? "");
      pane.unmount();
    }
  });
});

describe("a comment typed with an input method", () => {
  /** An input method's own key: while composing, or as WebKit reports the last one. */
  const composing = [{ isComposing: true }, { keyCode: 229 }];

  it("is neither added nor dropped by the keys that end a composition", () => {
    render(view());
    fireEvent.keyDown(screen.getByRole("button", { name: /Line 2: B/ }), { key: "Enter" });
    const box = screen.getByLabelText<HTMLTextAreaElement>("Review comment");
    fireEvent.change(box, { target: { value: "変換" } });
    for (const own of composing) {
      fireEvent.keyDown(box, { key: "Enter", ctrlKey: true, ...own });
      fireEvent.keyDown(box, { key: "Escape", ...own });
    }
    expect(listReviewComments(thread)).toEqual([]);
    expect(screen.getByLabelText<HTMLTextAreaElement>("Review comment").value).toBe("変換");
    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
    expect(listReviewComments(thread).map((comment) => comment.text)).toEqual(["変換"]);

    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const edit = screen.getByLabelText<HTMLTextAreaElement>("Edit review comment");
    fireEvent.change(edit, { target: { value: "変換後" } });
    for (const own of composing) {
      fireEvent.keyDown(edit, { key: "Enter", ctrlKey: true, ...own });
      fireEvent.keyDown(edit, { key: "Escape", ...own });
    }
    expect(screen.getByLabelText<HTMLTextAreaElement>("Edit review comment").value).toBe("変換後");
    fireEvent.keyDown(edit, { key: "Enter", ctrlKey: true });
    expect(listReviewComments(thread).map((comment) => comment.text)).toEqual(["変換後"]);
  });
});

describe("a diff read again under the person", () => {
  const lines = () => screen.getByRole("region", { name: "Diff lines" });
  const row = (name: RegExp) => within(lines()).getByRole("button", { name });
  const edited = (text: string): FsDiff => ({ ...diff, after: text });

  /** The row right above the element's review row. */
  function above(element: HTMLElement): string | null | undefined {
    return element.closest(".q-review-row")?.previousElementSibling?.getAttribute("aria-label");
  }

  it("keeps the draft, its caret and its lines when lines are inserted above", () => {
    const { rerender } = render(view());
    fireEvent.keyDown(row(/Line 2: B/), { key: "Enter" });
    const box = screen.getByLabelText<HTMLTextAreaElement>("Review comment");
    expect(document.activeElement).toBe(box);
    fireEvent.change(box, { target: { value: "Half a tho" } });
    rerender(view({ diff: edited("new\nnewer\na\nB\n") }));
    const now = screen.getByLabelText<HTMLTextAreaElement>("Review comment");
    expect(now).toBe(box);
    expect(document.activeElement).toBe(box);
    expect(now.value).toBe("Half a tho");
    expect(above(now)).toBe("Line 4: B");
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));
    expect(listReviewComments(thread)[0]).toMatchObject({
      startLine: 4,
      endLine: 4,
      lines: [{ number: 4, sign: "+", text: "B" }],
    });
  });

  it("does not quote other lines after an edit of the same length", () => {
    const { rerender } = render(view());
    fireEvent.keyDown(row(/Line 2: B/), { key: "Enter" });
    fireEvent.change(screen.getByLabelText("Review comment"), { target: { value: "Why B?" } });
    rerender(view({ diff: edited("a\nC\n") }));
    // The line is gone: the draft waits below the lines, text and quote intact.
    const box = screen.getByLabelText<HTMLTextAreaElement>("Review comment");
    expect(lines().contains(box)).toBe(false);
    expect(box.value).toBe("Why B?");
    expect(document.activeElement).toBe(box);
    fireEvent.click(screen.getByRole("button", { name: "Add comment" }));
    expect(listReviewComments(thread)[0]?.lines).toEqual([{ number: 2, sign: "+", text: "B" }]);
    expect(within(lines()).queryByText("Why B?")).toBeNull();
    expect(screen.getByText("1 comment is on lines this diff does not show.")).toBeTruthy();
  });

  it("moves a saved comment with its line, and hides it when the line is gone", () => {
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "Keep the original name.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    const { rerender } = render(view());
    rerender(view({ diff: edited("new\na\nB\n") }));
    expect(above(within(lines()).getByText("Keep the original name."))).toBe("Line 3: B");
    expect(listReviewComments(thread)[0]?.endLine).toBe(3);
    rerender(view({ diff: edited("new\na\nZ\n") }));
    expect(within(lines()).queryByText("Keep the original name.")).toBeNull();
    expect(screen.getByText("Keep the original name.")).toBeTruthy();
  });

  it("keeps the edit of a saved comment", () => {
    addReviewComment({
      threadId: thread,
      path: "a.txt",
      side: "new",
      startLine: 2,
      endLine: 2,
      lines: [{ number: 2, sign: "+", text: "B" }],
      text: "First words.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    const { rerender } = render(view());
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.change(screen.getByLabelText("Edit review comment"), {
      target: { value: "Better words" },
    });
    rerender(view({ diff: edited("a\nZ\n") }));
    expect(screen.getByLabelText<HTMLTextAreaElement>("Edit review comment").value).toBe(
      "Better words",
    );
  });

  it("does not move comments by the previous file's lines while the next one loads", () => {
    addReviewComment({
      threadId: thread,
      path: "b.txt",
      side: "new",
      startLine: 1,
      endLine: 1,
      lines: [{ number: 1, sign: "+", text: "B" }],
      text: "On the other file.",
      scope: "head",
      source: "head",
      sourceLabel: "HEAD",
    });
    render(view({ path: "b.txt", loading: true }));
    expect(listReviewComments(thread)[0]?.startLine).toBe(1);
  });

  it("keeps the selection on its line", () => {
    const { rerender } = render(view());
    fireEvent.click(row(/Line 2: B/));
    rerender(view({ diff: edited("new\na\nB\n") }));
    expect(row(/Line 3: B/).getAttribute("aria-pressed")).toBe("true");
    rerender(view({ diff: edited("new\na\nZ\n") }));
    expect(lines().querySelector("[aria-pressed=true]")).toBeNull();
  });
});

describe("hiding whitespace changes", () => {
  afterEach(() => act(() => setHideWhitespace(false)));

  it("draws a reindented line as context and labels the counts", () => {
    render(view({ diff: { ...diff, before: "if (a)\nb();\nc\n", after: "if (a)\n  b();\nC\n" } }));
    const bar = screen.getByText("HEAD").closest(".q-diff-bar") as HTMLElement;
    expect(within(bar).getByText("+2")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Hide whitespace changes" }));
    expect(within(bar).getByText("+1")).toBeTruthy();
    expect(within(bar).getByText("whitespace changes hidden")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^Line 2:/ })).toHaveLength(1);
    expect(
      screen.getByRole("button", { name: "Hide whitespace changes" }).getAttribute("aria-pressed"),
    ).toBe("true");
  });

  it("says when only whitespace changed", () => {
    act(() => setHideWhitespace(true));
    render(view({ diff: { ...diff, before: "a\nb\n", after: "\ta\nb \n" } }));
    expect(screen.getByText("Only spaces or tabs changed.")).toBeTruthy();
    expect(screen.queryByText(/No changes/)).toBeNull();
  });
});

describe("DiffView while it loads", () => {
  afterEach(cleanup);

  it("draws hunk lines in place of a loading sentence", async () => {
    render(view({ diff: null, loading: true }));
    await expectSkeletonLoad("Loading diff");
    expect(document.querySelector(".q-hunk-skel .q-hunk-skel-line")).not.toBeNull();
    // Head has no file list, so none is drawn.
    expect(document.querySelector(".q-diff-files")).toBeNull();
  });

  it("draws the file list and lines while a branch's files are listed", async () => {
    render(view({ diff: null, source: "branch", filesLoading: true }));
    await expectSkeletonLoad("Loading changed files");
    expect(document.querySelectorAll(".q-diff-files .q-diff-file").length).toBeGreaterThan(2);
  });
});
