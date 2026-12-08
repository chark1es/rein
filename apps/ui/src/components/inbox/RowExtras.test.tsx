// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { ThreadPullRequestBrief } from "@/gen";
import { i18n } from "@/lib/i18n";
import {
  DEFAULT_THREAD_ROW_LAYOUT,
  readThreadRowLayout,
  reloadThreadRowLayout,
  setThreadRowItem,
  THREAD_ROW_LAYOUT_KEY,
} from "@/lib/threadRowLayout";
import { MAX_PREVIOUS_HARNESSES, pullRequestWords, RowHarnesses, RowPullRequest } from "./RowExtras";

const t = (key: string, options?: Record<string, unknown>) =>
  i18n.t(`sidebar:${key}`, options ?? {}) as string;

const brief = (overrides: Partial<ThreadPullRequestBrief> = {}): ThreadPullRequestBrief => ({
  number: 212,
  repo: "chark1es/rein",
  ...overrides,
});

beforeEach(() => {
  window.localStorage.clear();
  reloadThreadRowLayout();
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  reloadThreadRowLayout();
});

describe("a row's pull request", () => {
  it("names its number, state and checks", () => {
    expect(pullRequestWords(brief({ state: "open", checks: "failing" }), t)).toEqual({
      short: "#212",
      label: "Pull request #212 in chark1es/rein · Open · Checks failing",
    });
  });

  it("says only what it knows before the first read", () => {
    expect(pullRequestWords(brief(), t).label).toBe("Pull request #212 in chark1es/rein");
    expect(pullRequestWords(brief({ state: "merged", checks: "unknown" }), t).label).toBe(
      "Pull request #212 in chark1es/rein · Merged",
    );
  });

  it("shows a checks dot only when checks are known", () => {
    const { container, rerender } = render(<RowPullRequest brief={brief({ checks: "passing" })} />);
    expect(container.querySelector(".q-row-ci.is-passing")).not.toBeNull();
    rerender(<RowPullRequest brief={brief({ checks: "unknown" })} />);
    expect(container.querySelector(".q-row-ci")).toBeNull();
  });
});

describe("a row's providers", () => {
  it("stacks the providers before a switch behind the current one", () => {
    const { container } = render(
      <RowHarnesses harness="codex" previous={["claude_code"]} showHistory />,
    );
    expect(screen.getByRole("img", { name: "Codex, earlier Claude Code" })).toBeTruthy();
    expect(container.querySelectorAll(".q-row-harness.is-earlier")).toHaveLength(1);
  });

  it("keeps at most a couple of earlier providers", () => {
    const { container } = render(
      <RowHarnesses
        harness="codex"
        previous={["opencode", "antigravity", "claude_code"]}
        showHistory
      />,
    );
    expect(container.querySelectorAll(".q-row-harness.is-earlier")).toHaveLength(
      MAX_PREVIOUS_HARNESSES,
    );
  });

  it("shows only the current provider when history is turned off", () => {
    const { container } = render(
      <RowHarnesses harness="codex" previous={["claude_code"]} showHistory={false} />,
    );
    expect(screen.getByRole("img", { name: "Codex" })).toBeTruthy();
    expect(container.querySelector(".is-earlier")).toBeNull();
  });
});

describe("the row layout setting", () => {
  it("shows everything until changed", () => {
    expect(readThreadRowLayout(window.localStorage)).toEqual(DEFAULT_THREAD_ROW_LAYOUT);
  });

  it("remembers each switch on this device", () => {
    setThreadRowItem("branch", false);
    expect(JSON.parse(window.localStorage.getItem(THREAD_ROW_LAYOUT_KEY) ?? "{}").branch).toBe(
      false,
    );
    expect(readThreadRowLayout(window.localStorage).branch).toBe(false);
    expect(readThreadRowLayout(window.localStorage).project).toBe(true);
  });

  it("falls back per item on a damaged value", () => {
    window.localStorage.setItem(THREAD_ROW_LAYOUT_KEY, JSON.stringify({ branch: "no", pullRequest: false }));
    expect(readThreadRowLayout(window.localStorage)).toEqual({
      ...DEFAULT_THREAD_ROW_LAYOUT,
      pullRequest: false,
    });
    window.localStorage.setItem(THREAD_ROW_LAYOUT_KEY, "{");
    expect(readThreadRowLayout(window.localStorage)).toEqual(DEFAULT_THREAD_ROW_LAYOUT);
  });
});
