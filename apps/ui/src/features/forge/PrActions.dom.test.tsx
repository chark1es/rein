// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SECOND_PRESS_MS } from "@/components/common/twoStep";
import type { ForgePrActions, ForgePrSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { type ActingOn, PrActionsPanel } from "./PrActions";

await ensureNamespaces(["pullRequests"]);

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const pr = {
  repo,
  number: 7,
  head_sha: "abc123",
  base_branch: "main",
  state: "open",
} as unknown as ForgePrSummary;
const yes = { available: true, block: null };
const not = { available: false, block: "not_applicable" as const };
const actions: ForgePrActions = {
  repo,
  number: 7,
  head_sha: "abc123",
  head_repo: null,
  merge_methods: ["squash"],
  merge: yes,
  approve: yes,
  request_changes: yes,
  close: yes,
  reopen: not,
  mark_ready: not,
  resolve_threads: yes,
  start: yes,
};
const onAct = vi.fn();
const panel = (held: { settling?: boolean; acting?: ActingOn; error?: string } = {}) => (
  <PrActionsPanel
    pr={pr}
    actions={actions}
    checks={null}
    error={held.error ?? null}
    settling={held.settling ?? false}
    moved={false}
    doubt={null}
    acting={held.acting ?? null}
    onAct={onAct}
    onReload={() => undefined}
    onRetry={() => undefined}
  />
);

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  onAct.mockReset();
});

it.each([
  ["the page reads the pull request again", { settling: true }],
  ["something else is sent", { acting: "mark_ready" }],
  ["what can be done could not be read", { error: "no answer" }],
])("asks for the merge again when %s in between", (_, held) => {
  const { rerender } = render(panel());
  const merge = () => screen.getByRole("button", { name: "Squash and merge" });
  fireEvent.click(merge());
  expect(screen.getByRole("button", { name: "Confirm merge" })).toBeTruthy();
  // It ends as it began: nothing on the panel says that there was a hold.
  rerender(panel(held));
  rerender(panel());
  act(() => vi.advanceTimersByTime(SECOND_PRESS_MS + 1));
  expect(screen.queryByRole("button", { name: "Confirm merge" })).toBeNull();
  fireEvent.click(merge());
  expect(onAct).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(SECOND_PRESS_MS + 1));
  fireEvent.click(screen.getByRole("button", { name: "Confirm merge" }));
  expect(onAct).toHaveBeenCalledExactlyOnceWith({ type: "merge", method: "squash" });
});
