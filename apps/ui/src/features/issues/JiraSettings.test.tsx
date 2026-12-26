// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, ResponseBody } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import { JiraSettings } from "./JiraSettings";
import type { IssueRequest } from "./store";

await ensureNamespaces(["issues", "settings"]);

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn() }),
  pushToast: vi.fn(),
}));

vi.mock("@/features/projects/store", () => ({
  useProjects: (selector: (state: Record<string, unknown>) => unknown) =>
    selector({ projects: [{ id: "proj_1", name: "widget", path: "/work/widget" }], byMachine: {} }),
}));

const account = {
  account_id: "jira_1",
  site: "https://acme.atlassian.net",
  email: "alice@example.test",
  name: "Alice Example",
  created_at: "2026-01-01T00:00:00Z",
};

/** A daemon with one account once `connected`, recording what it is asked. */
function daemon(connected: boolean, projectsError?: string) {
  const requests: ClientRequest[] = [];
  let accounts = connected ? [account] : [];
  const request: IssueRequest = async (body): Promise<ResponseBody> => {
    requests.push(body);
    switch (body.type) {
      case "jira_list_accounts":
      case "jira_connect":
        if (body.type === "jira_connect") accounts = [account];
        return { type: "jira_accounts", accounts, capabilities: {} as never };
      case "jira_project_bindings":
        return { type: "jira_project_bindings", bindings: [] };
      case "jira_list_projects":
        if (projectsError) throw new Error(projectsError);
        return { type: "jira_projects", projects: [], has_more: false };
      default:
        throw new Error(`unexpected request ${body.type}`);
    }
  };
  return { request, requests };
}

afterEach(cleanup);

describe("Jira settings", () => {
  it("connects with all three fields and forgets the token", async () => {
    const { request, requests } = daemon(false);
    render(<JiraSettings request={request} />);
    expect(await screen.findByText("No Jira site connected yet.")).toBeTruthy();
    const button = screen.getByRole("button", { name: "Connect and test" }) as HTMLButtonElement;
    const token = screen.getByLabelText("API token") as HTMLInputElement;
    expect(token.type).toBe("password");
    fireEvent.change(screen.getByLabelText("Site"), { target: { value: " acme " } });
    fireEvent.change(token, { target: { value: "fixture-token" } });
    expect(button.disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Atlassian email"), {
      target: { value: "alice@example.test" },
    });
    fireEvent.click(button);
    expect(await screen.findByText("acme.atlassian.net")).toBeTruthy();
    expect(requests.find((sent) => sent.type === "jira_connect")).toEqual({
      type: "jira_connect",
      site: "acme",
      email: "alice@example.test",
      api_token: "fixture-token",
    });
    await waitFor(() => expect(token.value).toBe(""));
    expect(await screen.findByText("widget")).toBeTruthy();
  });

  it("keeps a failed project list on the page, named by its site", async () => {
    const { request } = daemon(true, "Jira refused the request: no");
    render(<JiraSettings request={request} />);
    expect(
      await screen.findByText("acme.atlassian.net: Jira refused the request: no"),
    ).toBeTruthy();
  });

  it("does not call a failed load an empty one", async () => {
    render(<JiraSettings request={() => Promise.reject(new Error("the relay is unreachable"))} />);
    expect(await screen.findByText("the relay is unreachable")).toBeTruthy();
    expect(screen.queryByText("No Jira site connected yet.")).toBeNull();
  });
});
