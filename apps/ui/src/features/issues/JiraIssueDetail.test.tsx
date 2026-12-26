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
import { ensureNamespaces } from "@/lib/i18n";

import { JiraIssueDetail } from "./JiraIssueDetail";
import { JiraApi, jiraIssueRow } from "./jira";

await ensureNamespaces(["issues"]);

const toast = vi.hoisted(() => vi.fn());

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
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

function show(shown: JiraIssue, options: { fail?: string; readOnly?: boolean } = {}) {
  const requests: ClientRequest[] = [];
  const api = new JiraApi(async (request): Promise<ResponseBody> => {
    requests.push(request);
    switch (request.type) {
      case "jira_get_issue":
        return { type: "jira_issue", issue: shown, read_only: options.readOnly ?? false };
      case "jira_comment_issue":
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
      row={jiraIssueRow("jira_1", shown.summary)}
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
  };
}

const write = async (text: string) =>
  fireEvent.change(await screen.findByLabelText("New comment"), { target: { value: text } });

const disabled = (name: string) =>
  (screen.getByRole("button", { name }) as HTMLButtonElement).disabled;

afterEach(() => {
  cleanup();
  toast.mockReset();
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
