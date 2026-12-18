// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import type { ThreadSummary } from "@/gen";
import type { ApprovalItem } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

// The phone sheet's own chunk never arrives (offline, or renamed by a deploy).
vi.mock("@/components/thread/PhoneApproval", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

const respondApproval = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  respondApproval,
}));

import { PhoneApprovalSheet } from "@/components/shell/lazyDialogs";
import { PlainApprovalAnswer } from "./PlainApprovalAnswer";

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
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
    expect(screen.getByText("npm run deploy")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Retry/ })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    expect(respondApproval).toHaveBeenCalledWith("thr_phone", "a1", "approve", undefined);
    expect(onClose).toHaveBeenCalled();
  });

  it("answers a one-tap question by the choice's id", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    render(
      sheet({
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
      } as unknown as ApprovalItem),
    );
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
