// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import { subagentStore } from "@/features/subagents/subagentStore";
import type { SubagentView, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { ApprovalItem } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

// The phone sheet's own chunk never arrives (offline, or renamed by a deploy).
vi.mock("@/components/thread/PhoneApproval", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

vi.mock("@/hooks/use-media-query", async (original) => ({
  ...(await original<typeof import("@/hooks/use-media-query")>()),
  useIsPhone: () => true,
}));
const respondApproval = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  respondApproval,
}));

import { PhoneApprovalSheet } from "@/components/shell/lazyDialogs";
import { PlainApprovalAnswer } from "./PlainApprovalAnswer";

await ensureNamespaces(["thread"]);

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  subagentStore.setState({ ...subagentStore.getState(), byThread: {} });
  respondApproval.mockClear();
  vi.restoreAllMocks();
});

async function flush(): Promise<void> {
  for (let i = 0; i < 8; i += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

const thread = {
  thread_id: "thr_phone",
  host: "host_atlas",
  harness: "claude_code",
  title: "Ship it",
  workspace_path: "/home/you/site",
} as unknown as ThreadSummary;

function sheet(approval: ApprovalItem, onClose = vi.fn()) {
  return (
    <PhoneApprovalSheet
      thread={thread}
      hostName="atlas"
      approval={approval}
      onClose={onClose}
      fallbackBody={(retry) => (
        <PlainApprovalAnswer thread={thread} approval={approval} retry={retry} onDone={onClose} />
      )}
    />
  );
}

describe("the phone approval sheet without its code", () => {
  it("still answers a command approval from the thread's own form", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const onClose = vi.fn();
    render(
      sheet(
        {
          kind: "approval",
          itemId: "approval:a1",
          approvalId: "a1",
          approvalKind: "command",
          prompt: "npm run deploy",
          options: [],
        } as unknown as ApprovalItem,
        onClose,
      ),
    );
    await flush();
    expect(document.querySelector("[data-plain-approval]")).not.toBeNull();
    expect(screen.getByRole("dialog", { name: "Approval request" })).toBeTruthy();
    expect(screen.getByText(/host_atlas/)).toBeTruthy();
    expect(screen.getByText(/\/home\/you\/site/)).toBeTruthy();
    expect(screen.getByText("npm run deploy")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Retry/ })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    expect(respondApproval).toHaveBeenCalledWith("thr_phone", "a1", "approve", undefined);
    expect(onClose).toHaveBeenCalled();
  });

  const color = {
    kind: "approval",
    itemId: "approval:q1",
    approvalId: "q1",
    approvalKind: "question",
    prompt: "Color: Which color?",
    options: [
      { id: "q1.o1", label: "Red" },
      { id: "q1.o2", label: "Blue" },
    ],
    questions: [
      {
        id: "Which color?",
        header: "Color",
        question: "Which color?",
        options: [
          { id: "q1.o1", label: "Red", description: null },
          { id: "q1.o2", label: "Blue", description: null },
        ],
        multi_select: false,
      },
    ],
  } as unknown as ApprovalItem;

  it("sends typed words for a one-tap question with one Send button", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    render(sheet({ ...color, itemId: "approval:q2", approvalId: "q2" }));
    await flush();
    expect(screen.queryByRole("button", { name: "Send answer" })).toBeNull();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "dark green" } });
    fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
    expect(respondApproval).toHaveBeenCalledExactlyOnceWith(
      "thr_phone",
      "q2",
      "approve",
      JSON.stringify({ "Which color?": "dark green" }),
    );
  });

  it("answers a one-tap question by the choice's id", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    render(sheet(color));
    await flush();
    fireEvent.click(screen.getByRole("button", { name: "Blue" }));
    expect(respondApproval).toHaveBeenCalledTimes(1);
    const [, id, decision, optionId] = respondApproval.mock.calls[0] as unknown as [
      string,
      string,
      string,
      string,
    ];
    expect([id, decision]).toEqual(["q1", "approve"]);
    expect(optionId).toContain("q1.o2");
  });
});

it("keeps the last field and Send inside the phone scroll area after the sheet import fails", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const questions = Array.from({ length: 16 }, (_, index) => ({
    id: String(index),
    question: `Question ${index}`,
    header: "",
    options: [],
    multi_select: false,
  }));
  render(
    sheet({
      kind: "approval",
      itemId: "approval:long",
      approvalId: "long",
      approvalKind: "question",
      prompt: "Review",
      options: [],
      questions,
    } as unknown as ApprovalItem),
  );
  await flush();
  const fields = screen.getAllByRole("textbox");
  expect(fields).toHaveLength(16);
  const scroll = fields.at(-1)?.closest(".overflow-y-auto");
  expect(scroll?.closest('[data-presentation="sheet"]')).toBeTruthy();
  for (const field of fields) fireEvent.change(field, { target: { value: "Yes" } });
  const send = screen.getByRole("button", { name: "Send answer" });
  expect(scroll?.contains(send)).toBe(true);
  fireEvent.click(send);
  expect(respondApproval).toHaveBeenCalledOnce();
});

it("shows the remote requester and folder before the decision", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const child = {
    subagent_id: "sa_child",
    parent_thread_id: thread.thread_id,
    child_thread_id: "thr_child",
    task: "Run migrations",
    harness: "codex",
    host: "host_studio",
    workspace_path: "/srv/api",
    state: "awaiting_approval",
    remote: { machine_id: null, machine_name: "Studio", reachable: true, last_seen: null },
  } as unknown as SubagentView;
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: {
      [thread.thread_id]: {
        views: { [child.subagent_id]: child },
        loading: false,
        loaded: true,
        error: null,
      },
    },
  });
  render(
    sheet({
      kind: "approval",
      itemId: "approval:r1",
      approvalId: "r1",
      approvalKind: "command",
      prompt: "[Subagent] npm run migrate",
      options: [],
      subagentId: "sa_child",
    } as unknown as ApprovalItem),
  );
  await flush();
  expect(document.querySelector("[data-approval-asker]")?.textContent).toContain("Studio");
  const text = screen.getByRole("dialog").textContent;
  expect(text).toContain("Codex");
  expect(text).toContain("/srv/api");
  expect(text).not.toContain("/home/you/site");
});
