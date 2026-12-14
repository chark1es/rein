// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

/*
 * Each lazy screen awaits the namespaces its loader declares before it first
 * renders (PANE_NAMESPACES). These tests start from the startup catalogues
 * only and run nothing but the production preloads, so a screen that reads a
 * namespace its loader forgot shows the raw key here, as it would in the app.
 */

const request = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => ({ request }),
}));

import { FileDiff } from "@/components/panel/FileDiff";
import { LinkedPullRequestsMenu } from "@/features/forge/ThreadPullRequestBadge";
import { EnhancePromptButton } from "@/features/text-generation/EnhancePromptButton";
import type { FsDiff, ThreadIssue } from "@/gen";
import { i18n } from "@/lib/i18n";
import englishSettings from "@/lib/i18n/locales/en/settings.json";
import { preloadPanes } from "./lazyPanes";

// Only what opening a thread and a draft load in production.
await preloadPanes.thread();
await preloadPanes.newThread();

afterEach(() => {
  cleanup();
  request.mockReset();
});

const repo = {
  forge: "github",
  base_url: "https://github.com",
  owner: "rein",
  repo: "api",
} as const;

describe("a thread's first render with only its loader's namespaces", () => {
  it("labels a linked issue Open, not state.open", () => {
    const issue: ThreadIssue = {
      scope: { tracker: "forge", repo },
      issue_id: "12",
      account_id: "a1",
      state: {
        tracker: "forge",
        issue: {
          repo,
          number: 12,
          title: "Dark mode flickers",
          state: "open",
          author: "alice",
          labels: [],
          assignees: [],
          comment_count: 0,
          updated_at: "2026-01-01T00:00:00Z",
          web_url: "https://github.com/rein/api/issues/12",
        },
      },
      error: null,
      identifier: null,
      title: "Dark mode flickers",
      linked_at: "2026-01-01T00:00:00Z",
    };
    render(
      <LinkedPullRequestsMenu
        pulls={[]}
        issues={[issue]}
        onUnlink={() => undefined}
        onWatch={() => undefined}
        onUnwatch={() => undefined}
        onUnlinkIssue={() => undefined}
      />,
    );
    const label = screen.getByRole("button", { name: "Linked items" }).textContent ?? "";
    expect(label).toContain("rein/api#12 Open");
    expect(label).not.toContain("state.");
  });

  it("renders a cold inline diff's text, not its keys", () => {
    const diff: FsDiff = {
      path: "a.txt",
      against: { kind: "head" },
      label: "HEAD",
      before: "a",
      after: "b",
      binary: false,
      too_large: false,
      note: null,
    };
    const { container } = render(
      <FileDiff
        path="a.txt"
        diff={diff}
        added={1}
        removed={1}
        loading={false}
        onOpen={() => undefined}
      />,
    );
    expect(container.textContent).toContain("No newline at end of file");
    expect(container.textContent).not.toContain("diff.");
  });

  it("sends the real default prompt when Enhance runs before Settings ever opened", async () => {
    expect(i18n.hasLoadedNamespace("settings")).toBe(false);
    request.mockResolvedValue({ type: "prompt_enhanced", text: "A better prompt" });
    const target = { current: document.createElement("textarea") };
    target.current.value = "fix it";
    render(
      <EnhancePromptButton
        harness="claude_code"
        model="sonnet"
        selection="sonnet"
        text="fix it"
        target={target}
        disabled={false}
        onChange={() => undefined}
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    });
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    const [sent] = request.mock.calls[0] as [{ instructions: string }];
    expect(sent.instructions).toBe(englishSettings.chat.defaultPrompt);
  });
});
