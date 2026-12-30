import { beforeEach, describe, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({
  state: { threads: {}, logs: {} } as { threads: object; logs: object },
  respond: vi.fn(async (..._answer: unknown[]) => true),
}));
vi.mock("@/lib/store/appStore", () => ({
  threadTarget: (threadId: string) => ({ key: null, threadId }),
  sliceFor: () => app.state,
  respondApproval: app.respond,
}));

import { type ApprovalDraft, approvalDrafts } from "@/lib/sideDrafts";
import { answerApproval, wordsLeftOut } from "./answerApproval";

const KEY = ["host", "t1", "ap"];
const question = (id: string) => ({
  id,
  header: null,
  question: id,
  options: [],
  multi_select: false,
});

/** An approval of `kind` waits in the thread, and `draft` was typed on its card. */
function waits(kind: "question" | "plan" | "command", draft: ApprovalDraft): void {
  const approval = {
    kind: "approval",
    itemId: "i",
    approvalId: "ap",
    approvalKind: kind,
    prompt: "?",
    options: [],
    questions: kind === "question" ? [question("one"), question("two")] : [],
  };
  app.state = {
    threads: { t1: { host: "host" } },
    logs: { t1: { turns: [{ items: [approval] }], approvals: {} } },
  };
  approvalDrafts.write(KEY, draft);
}
const typed = (one: string, two = ""): ApprovalDraft => ({
  answers: [
    { picked: [], text: one },
    { picked: [], text: two },
  ],
  feedback: "",
});
const plan = (feedback: string): ApprovalDraft => ({ answers: [], feedback });
const back = (withdrawn = false) => {
  const draft = approvalDrafts.read(KEY);
  return draft && wordsLeftOut(draft, withdrawn);
};

beforeEach(() => {
  approvalDrafts.write(KEY, null);
  app.respond.mockReset();
  app.respond.mockResolvedValue(true);
});

describe("words typed on a card, once it is resolved", () => {
  it("come back after Skip, also when its reply was lost", async () => {
    waits("question", typed("dark green"));
    app.respond.mockResolvedValue(false);
    await answerApproval("t1", "ap", "deny");
    expect(back()).toBe("dark green");
    // The card can still be written on: the lost answer carried none of it.
    approvalDrafts.write(KEY, { ...approvalDrafts.read(KEY), ...typed("dark green, or teal") });
    expect(back()).toBe("dark green, or teal");
  });

  it("come back without those the answer carried, unless nobody took the answer", async () => {
    waits("question", typed("dark green", "none"));
    await answerApproval("t1", "ap", "approve", JSON.stringify({ one: "Blue", two: "none" }));
    expect(back()).toBe("dark green");
    expect(back(true)).toBe("dark green\nnone");
  });

  it("stay away when the question was answered elsewhere", () => {
    waits("question", typed("dark green"));
    expect(back()).toBe("");
    expect(back(true)).toBe("dark green");
  });
});

describe("feedback on a plan", () => {
  it("goes with Keep planning from the keyboard, as with the button", async () => {
    waits("plan", plan(" shorter "));
    await answerApproval("t1", "ap", "deny");
    expect(app.respond).toHaveBeenCalledExactlyOnceWith("t1", "ap", "deny", "shorter");
    expect(back()).toBe("");
  });

  it("ends with the plan it was about, and comes back if the approval did not go", async () => {
    waits("plan", plan("shorter"));
    await answerApproval("t1", "ap", "approve");
    expect(back()).toBe("");
    // An approved plan names no option, as one that ended by itself does.
    expect(back(true)).toBe("");

    app.respond.mockResolvedValue(false);
    await answerApproval("t1", "ap", "approve");
    expect(back(true)).toBe("shorter");
  });
});

describe("a card that takes no answer", () => {
  it.each([
    ["a saved copy", { cached: true }],
    ["one being answered", { approvals: { ap: { status: "sending" } } }],
    ["one that is resolved", { approvals: { ap: { status: "resolved" } } }],
  ])("%s is refused, and nothing is noted for it", async (_, log) => {
    waits("question", typed("dark green"));
    const { t1 } = app.state.logs as { t1: object };
    app.state = { ...app.state, logs: { t1: { ...t1, ...log } } };
    const before = approvalDrafts.read(KEY);
    expect(await answerApproval("t1", "ap", "deny")).toBe(false);
    expect(app.respond).not.toHaveBeenCalled();
    expect(approvalDrafts.read(KEY)).toBe(before);
  });
});

it("answers an approval nothing was typed for as it is", async () => {
  await answerApproval("t1", "gone", "approve", "allow");
  expect(app.respond).toHaveBeenCalledExactlyOnceWith("t1", "gone", "approve", "allow");
});
