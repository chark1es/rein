// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ForgePrSummary, ForgeRepoRef, ThreadSummary } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { formDrafts } from "@/lib/sideDrafts";

import { LinkPullRequestDialog } from "./LinkPullRequestDialog";
import { ForgeApi } from "./store";

await ensureNamespaces(["pullRequests"]);

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "rein",
  repo: "api",
};

const thread: ThreadSummary = {
  thread_id: "th_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Watch the PR",
  workspace_path: "/work/api",
  branch: "rein/pr-watch",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "working",
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  agent_state: "done",
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
  ttft_ms: null,
  context_window: null,
  context_fill_percent: null,
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
  placed_by_user: false,
  resume_at: null,
  rewind: "handoff",
  file_rewind: false,
  limit: null,
  queued_count: 0,
  queue_revision: 0,
  steer: true,
};

const summary: ForgePrSummary = {
  repo,
  number: 12,
  title: "Fix the widget",
  state: "open",
  author: "alice",
  head_branch: "fix-widget",
  base_branch: "main",
  head_sha: "abc",
  updated_at: "2026-01-01T00:00:00Z",
  web_url: "https://github.com/rein/api/pull/12",
  checks: "passing",
  review: "approved",
  draft: false,
};

function client(): { api: () => ForgeApi; request: ReturnType<typeof vi.fn> } {
  const request = vi.fn(async (body: { type: string; number?: number }) => {
    switch (body.type) {
      case "forge_detect_repo":
        return {
          type: "forge_repos",
          repos: [{ remote: "origin", repo, url: "git@github.com:rein/api.git" }],
        };
      case "forge_list_prs":
        return { type: "forge_prs", prs: [summary], page: 1, has_more: false };
      case "link_pull_request":
        return {
          type: "thread_pull_request",
          pull: {
            repo,
            number: body.number ?? 12,
            account_id: "a1",
            summary,
            error: null,
            watching: false,
            watch_notice: null,
            linked_at: "2026-01-01T00:00:00Z",
          },
        };
      default:
        throw new Error(`unexpected ${body.type}`);
    }
  });
  return {
    api: () => new ForgeApi((body) => request(body as never) as never),
    request,
  };
}

afterEach(() => {
  cleanup();
  formDrafts.write(["link-pr", "host_1", "th_1"], null);
});

describe("Link pull request dialog", () => {
  it("closes when another thread comes on screen, links nothing there and keeps the address", async () => {
    const calls: { type: string; thread_id?: string }[] = [];
    let answer: () => void = () => undefined;
    const api = () =>
      new ForgeApi(async (request) => {
        calls.push(request as { type: string; thread_id?: string });
        if (request.type === "forge_detect_repo") {
          return { type: "forge_repos", workspace: "/work/api", repos: [] } as never;
        }
        await new Promise<void>((resolve) => {
          answer = resolve;
        });
        return { type: "thread_pull_request", pull: {} } as never;
      });
    const other = { ...thread, thread_id: "th_2", title: "Another" };
    const onClose = vi.fn();
    const at = (shown: ThreadSummary, open = true) => (
      <LinkPullRequestDialog open={open} thread={shown} onClose={onClose} api={api} />
    );
    const field = () => screen.getByLabelText<HTMLInputElement>("Pull request URL");
    const view = render(at(thread));
    fireEvent.change(field(), { target: { value: "https://github.com/rein/api/pull/12" } });
    fireEvent.click(screen.getByRole("button", { name: "Link" }));
    await waitFor(() => expect(calls.filter(({ thread_id }) => thread_id)).toHaveLength(1));

    view.rerender(at(other));
    expect(onClose).toHaveBeenCalledTimes(1);
    view.rerender(at(other, false));
    // Opened again for the thread now shown: the first one's answer leaves it.
    view.rerender(at(other));
    expect(field().value).toBe("");
    onClose.mockClear();
    answer();
    await waitFor(() => expect(formDrafts.read(["link-pr", "host_1", "th_1"])).toBeNull());
    expect(onClose).not.toHaveBeenCalled();
    expect(calls.filter(({ thread_id }) => thread_id).map(({ thread_id }) => thread_id)).toEqual([
      "th_1",
    ]);

    fireEvent.change(field(), { target: { value: "https://github.com/rein" } });
    view.rerender(at(thread));
    view.rerender(at(thread, false));
    view.rerender(at(other));
    expect(field().value).toBe("https://github.com/rein");
    formDrafts.write(["link-pr", "host_1", "th_2"], null);
  });

  it("picks an open pull request from the workspace's repository", async () => {
    const { api, request } = client();
    const onClose = vi.fn();
    render(<LinkPullRequestDialog open thread={thread} onClose={onClose} api={api} />);

    const row = await screen.findByRole("button", { name: /Fix the widget/ });
    fireEvent.click(row);

    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(request).toHaveBeenCalledWith({
      type: "link_pull_request",
      thread_id: "th_1",
      account_id: null,
      repo,
      number: 12,
    });
  });

  it.each(["typed meanwhile", "after opening it again"])(
    "keeps an address %s, and the form it is in",
    async (when) => {
      const { request } = client();
      let answer: () => void = () => undefined;
      const answered = new Promise<void>((resolve) => {
        answer = resolve;
      });
      const api = () =>
        new ForgeApi(async (body) => {
          if (body.type === "link_pull_request") await answered;
          return request(body as never) as never;
        });
      const onClose = vi.fn();
      const at = (open: boolean) => (
        <LinkPullRequestDialog open={open} thread={thread} onClose={onClose} api={api} />
      );
      const field = () => screen.getByLabelText<HTMLInputElement>("Pull request URL");
      const type = (value: string) => fireEvent.change(field(), { target: { value } });
      const view = render(at(true));
      type("https://github.com/rein/api/pull/42");
      fireEvent.click(screen.getByRole("button", { name: "Link" }));
      const again = when === "after opening it again";
      if (again) {
        view.rerender(at(false));
        view.rerender(at(true));
      } else type("https://github.com/rein/api/pull/43");
      // To the end of what the answer sets off, so a clear or a close would show.
      await act(async () => {
        answer();
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
      expect(request.mock.calls.filter(([body]) => body.type === "link_pull_request")).toHaveLength(
        1,
      );
      expect(onClose).not.toHaveBeenCalled();
      // What was linked is gone; what was not is still there.
      expect(field().value).toBe(again ? "" : "https://github.com/rein/api/pull/43");
    },
  );

  it("keeps a typed address when another pull request is picked from the list", async () => {
    const { api } = client();
    const onClose = vi.fn();
    render(<LinkPullRequestDialog open thread={thread} onClose={onClose} api={api} />);
    fireEvent.change(screen.getByLabelText("Pull request URL"), {
      target: { value: "https://github.com/rein/api/pull/43" },
    });
    fireEvent.click(await screen.findByRole("button", { name: /Fix the widget/ }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(formDrafts.read(["link-pr", "host_1", "th_1"])).toEqual({
      url: "https://github.com/rein/api/pull/43",
    });
  });

  it("links a pasted pull request URL", async () => {
    const { api, request } = client();
    const onClose = vi.fn();
    render(<LinkPullRequestDialog open thread={thread} onClose={onClose} api={api} />);

    fireEvent.change(screen.getByLabelText("Pull request URL"), {
      target: { value: "https://github.com/rein/api/pull/42" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Link" }));

    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(request).toHaveBeenCalledWith(
      expect.objectContaining({ type: "link_pull_request", number: 42, repo }),
    );
  });
});

describe("Link pull request dialog in another language", () => {
  afterEach(async () => {
    await setLocalePreference("en");
  });

  it("words the dialog and a link it cannot read in Spanish", async () => {
    const { api, request } = client();
    await setLocalePreference("es");
    render(<LinkPullRequestDialog open thread={thread} onClose={() => undefined} api={api} />);

    expect(screen.getByRole("heading", { name: "Vincular pull request" })).toBeTruthy();
    expect(
      await screen.findByText("Pega un enlace o elige un pull request abierto de rein/api."),
    ).toBeTruthy();
    fireEvent.change(screen.getByLabelText("URL del pull request"), {
      target: { value: "not a link" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Vincular" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Ese no es un enlace de pull request que rein pueda leer",
    );
    expect(request).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: "link_pull_request" }),
    );
  });
});
