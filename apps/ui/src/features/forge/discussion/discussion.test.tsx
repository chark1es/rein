// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type {
  ClientRequest,
  ForgeFileDiff,
  ForgePrReviewTools,
  ForgePrWrite,
  ForgePrWritten,
  ResponseBody,
} from "@/gen";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { formDrafts } from "@/lib/sideDrafts";

const mock = vi.hoisted(() => ({
  request: vi.fn<(request: ClientRequest) => Promise<ResponseBody>>(),
  toast: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({ pushToast: mock.toast }));
vi.mock("../route/usePrRoute", async () => {
  const { ForgeApi } = await vi.importActual<typeof import("../store")>("../store");
  const api = new ForgeApi((request) => mock.request(request));
  const open = () => api;
  return { usePrApi: () => open };
});

import { forgetAccountDrafts } from "../commentDrafts";
import { ForgeApi, parsePatch } from "../store";
import { DiffLines } from "./DiffLines";
import { REVIEWS_KEY, reloadReviews, useDraftReview } from "./draftReview";
import {
  aboutLine,
  editDraft,
  isOnRow,
  keptLines,
  lineDraft,
  prScope,
  useKeptLines,
} from "./keptText";
import { LINE_PAGE } from "./linePages";
import { ResolveThread } from "./ResolveThread";
import { ReviewButton } from "./ReviewForm";
import { LabelPicker, ReviewerPicker } from "./SidePickers";
import { SubjectText, SubjectTitle } from "./SubjectText";
import { usePrDiscussion } from "./usePrDiscussion";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const HEAD = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const NEWER = "1".repeat(40);
const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const COMMENT = { type: "comment" as const, comment_id: "5" };

const file: ForgeFileDiff = {
  path: "a.ts",
  previous_path: null,
  status: "modified",
  additions: 1,
  deletions: 0,
  patch: "@@ -1 +1,2 @@\n keep\n+added",
  binary: false,
  truncated: false,
};

const tools: ForgePrReviewTools = {
  repo,
  number: 7,
  head_sha: HEAD,
  subjects: [
    { subject: { type: "pull_request" }, can_edit: true, can_react: false, reactions: [] },
    {
      subject: COMMENT,
      can_edit: true,
      can_react: true,
      reactions: [{ reaction: "heart", count: 2, mine: true }],
    },
  ],
  requested_reviewers: [{ kind: "user", id: "bob", name: null }],
  can_request_reviewers: true,
  can_label: true,
  verdicts: ["comment", "approve", "request_changes"],
  resolvable_threads: ["T1"],
  reopenable_threads: ["T2"],
};

const done: ForgePrWritten = { changed: true, web_url: null, problem: null };

function serve({
  change = {},
  write = async () => done,
  body = "Theirs",
}: {
  change?: Partial<ForgePrReviewTools>;
  write?: (write: ForgePrWrite) => Promise<ForgePrWritten>;
  body?: string;
} = {}) {
  mock.request.mockImplementation(async (request) => {
    switch (request.type) {
      case "forge_get_pr_review_tools":
        return { type: "forge_pr_review_tools", tools: { ...tools, ...change } };
      case "forge_list_pr_choices":
        return {
          type: "forge_pr_choices",
          choices: {
            reviewers: [{ kind: "team", id: "core", name: "Core" }],
            labels: [
              { name: "bug", color: "d73a4a" },
              { name: "docs", color: null },
            ],
            truncated: false,
            teams_hidden: false,
          },
        };
      case "forge_list_pr_comments":
        return {
          type: "forge_comments",
          page: {
            repo,
            number: 7,
            comments: [
              {
                comment_id: "5",
                author: "alice",
                body,
                created_at: "2026-01-01T00:00:00Z",
                updated_at: null,
                web_url: null,
              },
            ],
            threads: [],
            reviews: [],
            has_more: false,
          },
        };
      case "forge_write_pr":
        return { type: "forge_pr_written", written: await write(request.write) };
      default:
        throw new Error(`unexpected ${request.type}`);
    }
  });
}

const onWritten = vi.fn();
const onReadFailed = vi.fn();
const api = new ForgeApi((request) => mock.request(request));

function Page({
  head = HEAD,
  text = "Mine",
  may = true,
  shows = may,
}: {
  head?: string;
  text?: string;
  /** What the page's rule says when something is sent, and when it is drawn. */
  may?: boolean;
  shows?: boolean;
}) {
  const discussion = usePrDiscussion({
    repo,
    number: 7,
    accountId: "acct_1",
    signal: "",
    can: () => shows,
    press: () => (may ? { api } : null),
    onWritten,
    onReadFailed,
  });
  const draft = useDraftReview("acme#7", "acct_1");
  const unfinished = useKeptLines(discussion.scope);
  const target = { discussion, repo, number: 7, accountId: "acct_1" };
  return (
    <>
      <SubjectTitle discussion={discussion} title="Fix it" number={7} />
      <SubjectText discussion={discussion} subject={COMMENT} text={text} />
      <ResolveThread discussion={discussion} threadId="T1" />
      <ResolveThread discussion={discussion} threadId="T3" />
      <ReviewerPicker {...target} reviews={[]} />
      <LabelPicker {...target} labels={[{ name: "bug", color: null }]} />
      <DiffLines
        file={file}
        rows={parsePatch(file.patch)}
        drafted={draft.review.comments}
        draft={draft.lines}
        scope={discussion.scope}
        unfinished={unfinished}
        head={head}
        writable
      />
      <ReviewButton
        discussion={discussion}
        draft={draft}
        head={head}
        files={[file]}
        more={false}
        onOpenFile={() => {}}
      />
    </>
  );
}

const sent = () =>
  mock.request.mock.calls.flatMap(([request]) =>
    request.type === "forge_write_pr" ? [request] : [],
  );
const press = async (name: string | RegExp) =>
  fireEvent.click(await screen.findByRole("button", { name }));
const type = (name: string, value: string) =>
  fireEvent.change(screen.getByRole("textbox", { name }), { target: { value } });

/** Storage that takes everything but the reviews, until it is restored. */
const refuseReviews = () => {
  const setItem = Storage.prototype.setItem;
  return vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key,
    value,
  ) {
    if (key === REVIEWS_KEY) throw new DOMException("full", "QuotaExceededError");
    setItem.call(this, key, value);
  });
};

afterEach(() => {
  cleanup();
  forgetAccountDrafts("acct_1");
  window.localStorage.clear();
  reloadReviews();
  mock.request.mockReset();
  mock.toast.mockReset();
  onWritten.mockReset();
  onReadFailed.mockReset();
});

describe("editing", () => {
  it("saves a title over the one it was opened with, as the page's account", async () => {
    serve();
    render(<Page />);
    await press("Edit title");
    type("Title", "Fix it well");
    await press("Save");
    await waitFor(() => expect(onWritten).toHaveBeenCalledWith("edit"));
    expect(sent()).toEqual([
      {
        type: "forge_write_pr",
        account_id: "acct_1",
        repo,
        number: 7,
        write: { type: "edit", title: { before: "Fix it", after: "Fix it well" }, body: null },
      },
    ]);
  });

  it("shows a newer text and replaces it only when asked again", async () => {
    const edits: ForgePrWrite[] = [];
    serve({
      write: async (write) => {
        edits.push(write);
        if (edits.length === 1) throw new ReinRequestError(protoError("conflict", "changed"));
        return done;
      },
    });
    render(<Page />);
    await press("Edit comment");
    type("Comment", "Better");
    await press("Save");
    expect(await screen.findByText("Theirs")).toBeTruthy();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment" }).value).toBe(
      "Better",
    );
    await press("Replace their text");
    await waitFor(() => expect(edits).toHaveLength(2));
    expect(edits[1]).toMatchObject({ text: { before: "Theirs", after: "Better" } });
  });

  it("tells the page when the newer text may not be read any more", async () => {
    serve({
      write: () => Promise.reject(new ReinRequestError(protoError("conflict", "changed"))),
    });
    const served = mock.request.getMockImplementation();
    const refusal = new ReinRequestError(protoError("forbidden", "no access"));
    mock.request.mockImplementation(async (request) => {
      if (request.type === "forge_list_pr_comments") throw refusal;
      if (!served) throw new Error("not served");
      return served(request);
    });
    render(<Page />);
    await press("Edit comment");
    type("Comment", "Better");
    await press("Save");
    await waitFor(() => expect(onReadFailed).toHaveBeenCalledWith(refusal));
  });

  it("sends nothing for an unchanged text", async () => {
    serve();
    render(<Page />);
    await press("Edit comment");
    await press("Save");
    expect(await screen.findByRole("button", { name: "Edit comment" })).toBeTruthy();
    expect(sent()).toEqual([]);
  });
});

describe("reactions and threads", () => {
  it("takes back a reaction and resolves only what it may", async () => {
    serve();
    render(<Page />);
    await press("Heart: 2");
    await waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0]?.write).toEqual({
      type: "react",
      subject: COMMENT,
      reaction: "heart",
      on: false,
    });
    expect(screen.getAllByRole("button", { name: "Resolve" })).toHaveLength(1);
    await press("Resolve");
    await waitFor(() => expect(onWritten).toHaveBeenCalledWith("resolve_thread"));
  });
});

it("does not say that a reaction was not changed when the answer was lost", async () => {
  serve({
    write: () => Promise.reject(new ReinRequestError(clientProto("internal", "requestTimeout"))),
  });
  render(<Page />);
  await press("Heart: 2");
  await waitFor(() =>
    expect(mock.toast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Whether the reaction was changed is not known." }),
    ),
  );
});

describe("while the page may not send a change", () => {
  it("draws every control of the discussion as off", async () => {
    serve();
    render(<Page may={false} />);
    await screen.findByRole("button", { name: "Edit title" });
    const off = (name: string) =>
      expect(screen.getByRole<HTMLButtonElement>("button", { name }).disabled, name).toBe(true);
    off("Resolve");
    off("Heart: 2");
    off("Add a reaction");
    await press("Edit comment");
    type("Comment", "Better");
    off("Save");
    await press("Change labels");
    fireEvent.click(await screen.findByRole("checkbox", { name: "docs" }));
    for (const save of screen.getAllByRole<HTMLButtonElement>("button", { name: "Save" })) {
      expect(save.disabled).toBe(true);
    }
  });

  it("sends nothing though a control was still on, and keeps the words", async () => {
    serve();
    render(<Page may={false} shows />);
    await press("Heart: 2");
    await waitFor(() => expect(mock.toast).toHaveBeenCalled());
    await press("Resolve");
    await press("Edit comment");
    type("Comment", "Better");
    await press("Save");
    expect(await screen.findByText(/nothing was sent/)).toBeTruthy();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment" }).value).toBe(
      "Better",
    );
    expect(sent()).toEqual([]);
  });
});

describe("pickers", () => {
  it("sends one change with what was added and removed", async () => {
    serve();
    render(<Page />);
    await press("Change labels");
    fireEvent.click(await screen.findByRole("checkbox", { name: "docs" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "bug" }));
    expect(sent()).toEqual([]);
    await press("Save");
    await waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0]?.write).toEqual({ type: "set_labels", add: ["docs"], remove: ["bug"] });
  });

  it("asks a team and says what the forge left out", async () => {
    serve({ write: async () => ({ ...done, problem: "GitLab did not add core" }) });
    render(<Page />);
    await press("Change reviewers");
    fireEvent.click(await screen.findByRole("checkbox", { name: "core" }));
    await press("Save");
    await waitFor(() =>
      expect(mock.toast).toHaveBeenCalledWith(
        expect.objectContaining({ variant: "error", description: "GitLab did not add core" }),
      ),
    );
    expect(sent()[0]?.write).toEqual({
      type: "set_reviewers",
      add: [{ kind: "team", id: "core", name: "Core" }],
      remove: [],
    });
  });
});

describe("a review", () => {
  const draftLine = async () => {
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    await press("Add to review");
  };

  it("collects line comments and submits them with the commit on screen", async () => {
    serve();
    render(<Page />);
    await draftLine();
    expect(sent()).toEqual([]);
    await press("Review with 1 comment");
    const dialog = within(await screen.findByRole("dialog"));
    fireEvent.click(dialog.getByRole("radio", { name: "Request changes" }));
    const submit = dialog.getByRole<HTMLButtonElement>("button", { name: "Submit review" });
    expect(submit.disabled).toBe(true);
    type("Summary", "\n    const a = 1;\n    use(a);\n");
    fireEvent.click(submit);
    await waitFor(() => expect(onWritten).toHaveBeenCalledWith("submit_review"));
    expect(sent()[0]?.write).toEqual({
      type: "submit_review",
      verdict: "request_changes",
      // Indented lines are code: the first one keeps its spaces.
      body: "    const a = 1;\n    use(a);",
      comments: [{ path: "a.ts", previous_path: null, old_line: null, new_line: 2, body: "Why?" }],
      expected_head: HEAD,
    });
    expect(await screen.findByRole("button", { name: "Review" })).toBeTruthy();
  });

  it("keeps the draft when it was refused", async () => {
    serve({ write: () => Promise.reject(new Error("the head is now another")) });
    render(<Page />);
    await draftLine();
    await press("Review with 1 comment");
    await press("Submit review");
    expect(await screen.findByText("the head is now another")).toBeTruthy();
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(within(screen.getByRole("dialog")).getByText("Why?")).toBeTruthy();
  });

  it.each([
    ["was lost", clientProto("internal", "requestTimeout"), true],
    ["is a refusal", protoError("invalid_request", "a line is not in the diff"), false],
  ])(
    "shows what the forge has now unless its answer is a refusal: it %s",
    async (_what, answer, reads) => {
      serve({ write: () => Promise.reject(new ReinRequestError(answer)) });
      render(<Page />);
      await draftLine();
      await press("Review with 1 comment");
      await press("Submit review");
      const dialog = within(await screen.findByRole("dialog"));
      expect(await dialog.findByText("Why?")).toBeTruthy();
      await waitFor(() =>
        expect(
          dialog.getByRole<HTMLButtonElement>("button", { name: "Submit review" }).disabled,
        ).toBe(false),
      );
      expect(sent()).toHaveLength(1);
      expect(onWritten.mock.calls).toEqual(reads ? [["submit_review"]] : []);
    },
  );

  it("holds a review whose commit was replaced while it was open", async () => {
    serve();
    const { rerender } = render(<Page />);
    await draftLine();
    await press("Review with 1 comment");
    await screen.findByRole("dialog");
    rerender(<Page head={NEWER} />);
    expect(await screen.findByText(/New commits were pushed/)).toBeTruthy();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Submit review" }).disabled).toBe(
      true,
    );
  });
});

it("draws no controls on a forge that has none of this", async () => {
  mock.request.mockRejectedValue(new ReinRequestError(protoError("unsupported", "no")));
  render(<Page />);
  await waitFor(() => expect(mock.request).toHaveBeenCalled());
  for (const name of ["Edit title", "Edit comment", "Resolve", "Change labels", "Review"]) {
    expect(screen.queryByRole("button", { name })).toBeNull();
  }
});

describe("a long diff", () => {
  const long: ForgeFileDiff = {
    ...file,
    path: "long.txt",
    patch: `@@ -0,0 +1,10000 @@\n${Array.from({ length: 10_000 }, (_, n) => `+line ${n + 1}`).join("\n")}`,
  };
  const rows = parsePatch(long.patch);
  const lines = () => document.querySelectorAll(".q-ln").length;
  const fixed = {
    draft: { add: vi.fn(), edit: vi.fn(), remove: vi.fn() },
    scope: [],
    unfinished: [],
    head: HEAD,
    writable: true,
  };

  it("mounts one page of lines, and the next one from a button that keeps the focus", () => {
    render(<DiffLines file={long} rows={rows} drafted={[]} {...fixed} />);
    // The hunk's own header is a row, too.
    expect(lines()).toBe(LINE_PAGE - 1);
    const more = screen.getByText(/^Show more/);
    more.focus();
    fireEvent.click(more);
    expect(lines()).toBe(2 * LINE_PAGE - 1);
    expect(document.activeElement).toBe(screen.getByText(/^Show more/));
  });

  it("mounts a drafted comment past the page, with the lines around it", () => {
    const comment = {
      id: "c",
      path: "long.txt",
      previousPath: null,
      oldLine: null,
      newLine: 9_000,
      line: "line 9000",
      head: HEAD,
      body: "Look here",
    };
    render(<DiffLines file={long} rows={rows} drafted={[comment]} {...fixed} />);
    expect(screen.getByText("Look here")).toBeTruthy();
    expect(screen.getByText("line 9001")).toBeTruthy();
    expect(screen.queryByText("line 5000")).toBeNull();
    expect(lines()).toBeLessThan(LINE_PAGE + 50);
    expect(screen.getAllByText(/^Show more/)).toHaveLength(2);
  });
});

describe("the keyboard's place", () => {
  it("goes back to the pencil when a title edit closes", async () => {
    serve();
    render(<Page />);
    await press("Edit title");
    expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "Title" }));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Title" }), { key: "Escape" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Edit title" }));
  });

  it("keeps the editor open and says why when this device cannot store the comment", async () => {
    serve();
    render(<Page />);
    const body = () =>
      screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Comment on line 2" }).value;
    const stored = () => window.localStorage.getItem(REVIEWS_KEY);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    const refuse = refuseReviews();
    await press("Add to review");
    expect(screen.getByRole("alert").textContent).toMatch(/storage is full or blocked/);
    expect(body()).toBe("Why?");
    // It is not drawn as a comment of the review either.
    expect(screen.queryByText("Draft, not submitted yet")).toBeNull();
    // Kept for now is an own choice, and the browser asks before it is lost.
    await press("Keep until reload");
    expect(screen.queryByRole("textbox", { name: "Comment on line 2" })).toBeNull();
    expect(screen.getAllByText("Draft, not submitted yet")).toHaveLength(1);
    expect(stored()).toBeNull();
    const leave = () => {
      const event = new Event("beforeunload", { cancelable: true });
      window.dispatchEvent(event);
      return event.defaultPrevented;
    };
    expect(leave()).toBe(true);
    refuse.mockRestore();
    // Asked again, it could be stored: nothing is left to ask about.
    expect(leave()).toBe(false);
    expect(stored()).toContain("Why?");
  });

  it("adds a refused comment once when it is tried again, and leaves a refused change out", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    const first = refuseReviews();
    await press("Add to review");
    first.mockRestore();
    await press("Add to review");
    expect(screen.getAllByText("Draft, not submitted yet")).toHaveLength(1);

    const drafted = screen.getByText("Draft, not submitted yet").parentElement as HTMLElement;
    fireEvent.click(within(drafted).getByRole("button", { name: "Edit" }));
    type("Comment", "Because");
    const second = refuseReviews();
    await press("Save");
    expect(screen.getByRole("alert")).toBeTruthy();
    await press("Cancel");
    second.mockRestore();
    expect(screen.getByText("Why?")).toBeTruthy();
    expect(screen.queryByText("Because")).toBeNull();
  });

  it("goes back to the line when its comment is written", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Comment on line 2" }));
  });
});

describe("words that are not finished", () => {
  const box = (name: string) => screen.getByRole<HTMLTextAreaElement>("textbox", { name });

  it("stay on their line while another is written on, and through a new mount", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    await press("Comment on line 1");
    type("Comment on line 1", "And here");
    expect(box("Comment on line 2").value).toBe("Why?");
    cleanup();

    render(<Page />);
    expect(box("Comment on line 1").value).toBe("And here");
    expect(box("Comment on line 2").value).toBe("Why?");
    // Nobody opened them now, so they take no focus.
    expect(document.activeElement).toBe(document.body);
    // Emptied, it is still the box the person is typing in.
    act(() => box("Comment on line 2").focus());
    type("Comment on line 2", "");
    expect(box("Comment on line 2").value).toBe("");
  });

  it("go once they are in the review, or when they are discarded", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    await press("Add to review");
    await press("Comment on line 1");
    type("Comment on line 1", "Never mind");
    await press("Cancel");
    cleanup();
    render(<Page />);
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByText("Why?")).toBeTruthy();
  });

  it("are on no line of another commit, nor on one that says something else", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    cleanup();
    const [line] = keptLines(prScope("acct_1", repo, 7));
    expect(line?.line).toMatchObject({ head: HEAD, path: "a.ts", newLine: 2 });
    const row = { kind: "add" as const, oldLine: null, newLine: 2 };
    expect(line && isOnRow(line.line, { ...row, text: "added" })).toBe(true);
    expect(line && isOnRow(line.line, { ...row, text: "something else" })).toBe(false);
  });

  it("keep a change to a drafted comment", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    await press("Add to review");
    await press("Edit");
    type("Comment", "Why so?");
    cleanup();
    render(<Page />);
    expect(box("Comment").value).toBe("Why so?");
    await press("Save");
    expect(screen.getByText("Why so?")).toBeTruthy();
  });

  it("save an edit that came back against the text it was made from", async () => {
    serve({ write: () => Promise.reject(new Error("offline")) });
    render(<Page />);
    await press("Edit comment");
    type("Comment", "Better");
    cleanup();
    render(<Page />);
    expect(box("Comment").value).toBe("Better");
    await press("Save");
    expect(await screen.findByText("offline")).toBeTruthy();
    expect(sent().at(-1)?.write).toMatchObject({ text: { before: "Mine", after: "Better" } });
    cleanup();
    // The save had arrived after all: the forge has these very words.
    render(<Page text="Better" />);
    expect(screen.queryByRole("textbox", { name: "Comment" })).toBeNull();
  });

  it("go with the account they were typed for, and with no other", async () => {
    serve();
    render(<Page />);
    await press("Comment on line 2");
    type("Comment on line 2", "Why?");
    cleanup();
    forgetAccountDrafts("acct_2");
    expect(keptLines(prScope("acct_1", repo, 7))).toHaveLength(1);
    forgetAccountDrafts("acct_1");
    expect(keptLines(prScope("acct_1", repo, 7))).toEqual([]);
  });

  it("are left alone by a late answer about older ones", async () => {
    let refuse: () => void = () => undefined;
    serve({
      write: () =>
        new Promise((_, reject) => {
          refuse = () => reject(new ReinRequestError(protoError("conflict", "changed")));
        }),
    });
    render(<Page />);
    await press("Edit comment");
    type("Comment", "First");
    await press("Save");
    // Typed in another window while the answer is on its way.
    const at = editDraft(prScope("acct_1", repo, 7), "comment:5", "body");
    act(() => formDrafts.write(at, { text: "Newer", before: "Mine" }));
    await act(async () => refuse());
    expect(await screen.findByText("Theirs")).toBeTruthy();
    expect(formDrafts.read(at)).toEqual({ text: "Newer", before: "Mine" });
  });

  it("are not brought back by a late answer once the account is removed", async () => {
    let refuse: () => void = () => undefined;
    serve({
      write: () =>
        new Promise((_, reject) => {
          refuse = () => reject(new ReinRequestError(protoError("conflict", "changed")));
        }),
    });
    render(<Page />);
    await press("Edit comment");
    type("Comment", "First");
    await press("Save");
    act(() => forgetAccountDrafts("acct_1"));
    await act(async () => refuse());
    expect(formDrafts.list(["pr-edit", "acct_1"])).toEqual([]);
  });

  it("change a drafted comment only on the line and the commit they were typed on", () => {
    const comment = {
      id: "c1",
      path: "a.ts",
      previousPath: null,
      oldLine: null,
      newLine: 2,
      line: "added",
      head: HEAD,
      body: "Why?",
    };
    const place = { path: "a.ts", head: HEAD, oldLine: null, newLine: 2 };
    const parts = lineDraft(prScope("acct_1", repo, 7), place, "c1");
    formDrafts.write(parts, { ...aboutLine(place, "added"), text: "Why so?" });
    const [kept] = keptLines(prScope("acct_1", repo, 7));
    const draw = (patch: string, head: string) => (
      <DiffLines
        file={{ ...file, patch }}
        rows={parsePatch(patch)}
        drafted={[comment]}
        draft={{ add: vi.fn(), edit: vi.fn(), remove: vi.fn() }}
        scope={prScope("acct_1", repo, 7)}
        unfinished={kept ? [kept.line] : []}
        head={head}
        writable
      />
    );
    const view = render(draw(file.patch ?? "", HEAD));
    expect(box("Comment").value).toBe("Why so?");
    // Other code under the same number: neither the comment nor its change is there.
    view.rerender(draw("@@ -1 +1,2 @@\n keep\n+something else", NEWER));
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByText("Why?")).toBeNull();
  });
});
