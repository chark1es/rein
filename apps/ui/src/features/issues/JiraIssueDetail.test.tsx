// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ClientRequest,
  ForgeIssueCapabilities,
  JiraCommentVisibility,
  JiraIssue,
  ResponseBody,
} from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

import { forgetIssueEdits } from "./issueEdits";
import { JiraIssueDetail } from "./JiraIssueDetail";
import { JiraApi, jiraIssueRow } from "./jira";
import type { IssueRow } from "./store";

await ensureNamespaces(["issues", "thread"]);

const toast = vi.hoisted(() => vi.fn());
const client = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  pushToast: toast,
}));

vi.mock("@/components/thread/ForgeMarkdown", () => ({
  ForgeMarkdown: ({ text }: { text: string }) => <div>{text}</div>,
}));

const capabilities: ForgeIssueCapabilities = {
  read: true,
  write: true,
  comments: true,
  labels: true,
  assignees: true,
  close_reason: false,
  search: true,
  assigned_filter: true,
  created_filter: true,
  mentioning_filter: false,
  linked_pull_requests: true,
  create: true,
};

function issue(serviceDesk: boolean, overrides: Partial<JiraIssue> = {}): JiraIssue {
  return {
    summary: {
      id: "10001",
      key: "OPS-1",
      title: "Printer is on fire",
      status_name: "To Do",
      status_category: "to_do",
      issue_type: "Task",
      site: "https://acme.atlassian.net",
      jira_project_id: "10000",
      project_key: "OPS",
      service_desk: serviceDesk,
      author: "Bo Example",
      assignees: [],
      labels: [],
      updated_at: null,
      url: "https://acme.atlassian.net/browse/OPS-1",
    },
    description: "It burns.",
    description_editable: true,
    created_at: null,
    comments: [
      {
        id: "1",
        author: "Bo Example",
        body: "Help!",
        visibility: serviceDesk ? "public" : null,
        created_at: "2026-01-01T00:00:00Z",
        updated_at: null,
      },
    ],
    comments_next_cursor: null,
    transitions: [],
    linked_pull_requests: [],
    ...overrides,
  };
}

function show(
  shown: JiraIssue,
  options: {
    fail?: string;
    readOnly?: boolean;
    host?: string;
    answered?: Promise<void>;
    /** Access is withdrawn after the first page of comments. */
    refuseMore?: boolean;
    /** The row it is opened from, where that is not the issue's own. */
    row?: IssueRow;
  } = {},
) {
  const requests: ClientRequest[] = [];
  const api = new JiraApi(async (request): Promise<ResponseBody> => {
    requests.push(request);
    switch (request.type) {
      case "jira_get_issue":
        if (options.refuseMore && request.comments_after !== null) {
          throw new ReinRequestError(protoError("forbidden", "no access to the issue"));
        }
        return { type: "jira_issue", issue: shown, read_only: options.readOnly ?? false };
      case "jira_update_issue":
        return {
          type: "jira_issue",
          issue: { ...shown, description: request.update.body ?? shown.description },
          read_only: false,
        };
      case "jira_comment_issue":
        await options.answered;
        if (options.fail) throw new Error(options.fail);
        return {
          type: "jira_issue_comment_posted",
          comment: {
            id: "2",
            author: "Alice Example",
            body: request.body,
            visibility: request.visibility,
            created_at: "2026-01-02T00:00:00Z",
            updated_at: null,
          },
        };
      default:
        throw new Error(`unexpected ${request.type}`);
    }
  });
  render(
    <JiraIssueDetail
      host={options.host ?? "host_1"}
      row={options.row ?? jiraIssueRow("jira_1", shown.summary)}
      capabilities={capabilities}
      threadId={null}
      linked={false}
      fallback={<p>reading</p>}
      onChanged={vi.fn()}
      onLinkChange={vi.fn()}
      api={() => api}
    />,
  );
  return {
    comments: () =>
      requests.filter(
        (request): request is Extract<ClientRequest, { type: "jira_comment_issue" }> =>
          request.type === "jira_comment_issue",
      ),
    reads: () => requests.filter((request) => request.type === "jira_get_issue").length,
    updates: () => requests.filter((request) => request.type === "jira_update_issue"),
  };
}

const write = async (text: string) =>
  fireEvent.change(await screen.findByLabelText("New comment"), { target: { value: text } });

const disabled = (name: string) =>
  (screen.getByRole("button", { name }) as HTMLButtonElement).disabled;

afterEach(() => {
  cleanup();
  forgetIssueEdits("jira_1");
  toast.mockReset();
});

it("keeps nothing of an issue whose next comments are refused", async () => {
  show(issue(false, { comments_next_cursor: "1" }), { refuseMore: true });
  await screen.findByText("Help!");
  fireEvent.click(screen.getByRole("button", { name: "Load more comments" }));
  expect((await screen.findByRole("alert")).textContent).toContain("no access to the issue");
  expect(screen.queryByText("Help!")).toBeNull();
  expect(screen.queryByText("It burns.")).toBeNull();
  // It is said once, in the issue's place.
  expect(toast).not.toHaveBeenCalled();
});

it("shows no issue of another site under this row's number", async () => {
  const other = issue(false);
  other.summary.site = "https://other.atlassian.net";
  other.description = "Not yours.";
  const row = jiraIssueRow("jira_1", issue(false).summary);
  show(other, { row });
  expect((await screen.findByRole("alert")).textContent).toContain("another Jira site");
  expect(screen.queryByText("Not yours.")).toBeNull();
  expect(screen.queryByLabelText("New comment")).toBeNull();
});

it("reads the issue again when nobody knows whether a comment was posted", async () => {
  const sent = show(issue(true), { fail: "The connection to Jira was lost" });
  await write("Secret");
  fireEvent.click(screen.getByRole("radio", { name: "Internal" }));
  const before = sent.reads();
  fireEvent.click(await screen.findByRole("button", { name: "Add internal note" }));
  await waitFor(() => expect(sent.reads()).toBe(before + 1));
  expect(sent.comments()).toHaveLength(1);
});

describe("Jira Service Management comments", () => {
  it("sends nothing until someone chose who reads it", async () => {
    const sent = show(issue(true));
    await write("On it.");
    for (const name of ["Internal", "Public"]) {
      expect(screen.getByRole("radio", { name }).getAttribute("aria-checked")).toBe("false");
    }
    expect(disabled("Comment")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    expect(sent.comments()).toHaveLength(0);
    expect(screen.getByText("Choose who can read this comment.")).toBeTruthy();
  });

  it.each<[string, JiraCommentVisibility, string]>([
    ["Internal", "internal", "Add internal note"],
    ["Public", "public", "Reply to customer"],
  ])("sends %s as chosen, then asks again", async (choice, visibility, button) => {
    const sent = show(issue(true));
    await write("On it.");
    fireEvent.click(screen.getByRole("radio", { name: choice }));
    fireEvent.click(await screen.findByRole("button", { name: button }));
    await waitFor(() => expect(sent.comments()).toHaveLength(1));
    expect(sent.comments()[0]).toMatchObject({ body: "On it.", visibility });
    expect(await screen.findByText("On it.")).toBeTruthy();
    // The next comment has no audience yet.
    await write("And another.");
    expect(disabled("Comment")).toBe(true);
  });

  it("keeps the draft and its audience after a refusal, and tries nothing else", async () => {
    const sent = show(issue(true), { fail: "The comment was not posted" });
    await write("Secret");
    fireEvent.click(screen.getByRole("radio", { name: "Internal" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add internal note" }));
    expect((await screen.findByRole("alert")).textContent).toBe("The comment was not posted");
    expect(sent.comments()).toHaveLength(1);
    expect((screen.getByLabelText("New comment") as HTMLTextAreaElement).value).toBe("Secret");
    expect(screen.getByRole("button", { name: "Add internal note" })).toBeTruthy();
  });

  it("has no audience to choose outside a service desk", async () => {
    const sent = show(issue(false));
    await write("Done.");
    expect(screen.queryByRole("radio")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Comment" }));
    await waitFor(() => expect(sent.comments()).toHaveLength(1));
    expect(sent.comments()[0]?.visibility).toBeNull();
  });
});

describe("text typed on a Jira issue whose page mounts afresh", () => {
  const comment = () => screen.getByLabelText<HTMLTextAreaElement>("New comment");
  const body = () => screen.getByLabelText<HTMLTextAreaElement>("Issue description");

  it("brings a comment back without an audience, and sends nothing", async () => {
    show(issue(true));
    await write("Only for the team");
    fireEvent.click(screen.getByRole("radio", { name: "Internal" }));
    cleanup();

    const sent = show(issue(true));
    await screen.findByLabelText("New comment");
    expect(comment().value).toBe("Only for the team");
    for (const name of ["Internal", "Public"]) {
      expect(screen.getByRole("radio", { name }).getAttribute("aria-checked")).toBe("false");
    }
    expect(disabled("Comment")).toBe(true);
    expect(sent.comments()).toHaveLength(0);
  });

  it("shows nothing of it on another computer", async () => {
    show(issue(true));
    await write("Only for the team");
    fireEvent.change(body(), { target: { value: "It smokes." } });
    cleanup();

    show(issue(true), { host: "host_2" });
    await screen.findByLabelText("New comment");
    expect(comment().value).toBe("");
    expect(body().value).toBe("It burns.");
  });

  it("forgets a comment posted after the page was left, unless it was changed", async () => {
    for (const [typedSince, left] of [
      [null, ""],
      ["Another one", "Another one"],
    ] as const) {
      let answer = () => {};
      const answered = new Promise<void>((resolve) => {
        answer = resolve;
      });
      const first = show(issue(false), { answered });
      await write("Done.");
      fireEvent.click(screen.getByRole("button", { name: "Comment" }));
      await waitFor(() => expect(first.comments()).toHaveLength(1));
      cleanup();

      show(issue(false));
      await screen.findByLabelText("New comment");
      expect(comment().value).toBe("Done.");
      if (typedSince !== null) await write(typedSince);
      answer();
      await waitFor(() => {
        expect(comment().value).toBe(left);
      });
      cleanup();
      forgetIssueEdits("jira_1");
    }
  });

  it("saves a field that was brought back only on Save", async () => {
    show(issue(false));
    await screen.findByLabelText("Issue description");
    fireEvent.change(body(), { target: { value: "It smokes." } });
    cleanup();

    const sent = show(issue(false));
    await screen.findByText("Unsaved changes");
    expect(body().value).toBe("It smokes.");
    fireEvent.blur(body());
    expect(sent.updates()).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByText("Unsaved changes")).toBeNull());
    expect(sent.updates()).toMatchObject([{ update: { body: "It smokes.", title: null } }]);
    expect(body().value).toBe("It smokes.");
  });

  it("never sends a kept description Jira no longer lets us edit", async () => {
    show(issue(false));
    await screen.findByLabelText("Issue description");
    fireEvent.change(body(), { target: { value: "It smokes." } });
    cleanup();

    show(issue(false, { description_editable: false }));
    expect(await screen.findByText("It burns.")).toBeTruthy();
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });
});

describe("a Jira issue's fields", () => {
  it("does not offer to edit a description Markdown would damage", async () => {
    show(issue(false, { description_editable: false }));
    expect(await screen.findByText("It burns.")).toBeTruthy();
    expect(screen.queryByLabelText("Issue description")).toBeNull();
    expect(screen.getByText(/can only be edited in Jira/)).toBeTruthy();
  });

  it("offers no writes for a project nobody attached", async () => {
    show(issue(true), { readOnly: true });
    expect(await screen.findByText(/its issues are read-only/)).toBeTruthy();
    expect(screen.queryByLabelText("New comment")).toBeNull();
    expect(screen.queryByLabelText("Issue title")).toBeNull();
  });
});
