// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { subagentStore } from "@/features/subagents/subagentStore";
import type { HostSummary, SubagentView, ThreadSummary } from "@/gen";
import { wordsLeftOut } from "@/lib/answerApproval";
import { setMultilineEnter } from "@/lib/chatSettings";
import { ensureNamespaces } from "@/lib/i18n";
import { approvalDrafts } from "@/lib/sideDrafts";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { ApprovalCard } from "./ApprovalCard";
import { PhoneApprovalSheet } from "./PhoneApproval";

await ensureNamespaces(["thread"]);

const respondApproval = vi.hoisted(() => vi.fn(async (..._answer: unknown[]) => true));
vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  respondApproval,
}));

// The answer fields load lazily in the app; here they are there at once.
vi.mock("./lazyAnswers", async () => await import("./ApprovalAnswer"));

const initial = getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  respondApproval.mockClear();
});

const thread = {
  thread_id: "thr_ask",
  host: "host_atlas",
  harness: "claude_code",
  title: "Pick a color",
  workspace_path: "/home/you/site",
  agent_state: "awaiting_approval",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function seed(approval: ApprovalItem): void {
  const log = createThreadLog();
  log.loaded = true;
  log.turns.push({
    id: "turn_1",
    startedAt: new Date().toISOString(),
    status: "running",
    items: [approval],
    usage: null,
    changes: null,
  });
  store.setState({
    ...getState(),
    connection: { ...getState().connection, status: "online" },
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas", online: true } as HostSummary },
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
}

const colorQuestion = {
  id: "Which color do you prefer?",
  header: "Color",
  question: "Which color do you prefer?",
  options: [
    { label: "Red", description: "Write red" },
    { label: "Blue", description: null },
  ],
  multi_select: false,
};

describe("a card from this device's saved copy (ADR-322)", () => {
  const approval = {
    kind: "approval",
    itemId: "approval:s1",
    approvalId: "s1",
    approvalKind: "command",
    prompt: "cargo test",
    options: [{ id: "once", label: "Allow once", decision: "approve" }],
  } as ApprovalItem;
  const cached = (is: boolean) =>
    act(() => {
      const log = getState().logs[thread.thread_id] ?? createThreadLog();
      store.setState({
        ...getState(),
        logs: { [thread.thread_id]: { ...log, cached: is } as typeof log },
      });
    });
  const names = ["Allow once", /^Deny/, /^Approve/] as const;

  it.each([
    ["the card", () => <ApprovalCard threadId={thread.thread_id} />],
    [
      "the phone's sheet",
      () => (
        <PhoneApprovalSheet
          thread={thread}
          hostName="atlas"
          approval={approval}
          onClose={() => undefined}
        />
      ),
    ],
  ])("holds its answers back and says why, on %s", async (_, view) => {
    seed(approval);
    cached(true);
    render(view());
    const button = (name: string | RegExp) => screen.findByRole("button", { name });
    for (const name of names) {
      const answer = await button(name);
      expect(answer.getAttribute("aria-disabled")).toBe("true");
      fireEvent.click(answer);
    }
    expect(respondApproval).not.toHaveBeenCalled();
    expect(screen.getByText(/copy saved on this device/)).toBeTruthy();
    // The thread was read: the same request can be answered.
    cached(false);
    expect(screen.queryByText(/copy saved on this device/)).toBeNull();
    const approve = await button(/^Approve/);
    expect(approve.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(approve);
    await waitFor(() => expect(respondApproval).toHaveBeenCalledTimes(1));
  });
});

describe("a press on an answer (ADR-322)", () => {
  const command = (id: string) =>
    ({
      kind: "approval",
      itemId: `approval:${id}`,
      approvalId: id,
      approvalKind: "command",
      prompt: `run ${id}`,
      options: [{ id: "once", label: "Allow once", decision: "approve" }],
    }) as ApprovalItem;
  const question = (id: string) =>
    ({
      ...command(id),
      approvalKind: "question",
      options: [],
      questions: [colorQuestion],
    }) as ApprovalItem;
  const button = (name: string | RegExp) => screen.getByRole("button", { name });

  it.each<[string, (id: string) => ApprovalItem, string | RegExp]>([
    ["Approve", command, /^Approve/],
    ["Deny", command, /^Deny/],
    ["an option", command, "Allow once"],
    ["a question's one-tap answer", question, /^Red/],
  ])("on %s never answers the request that took its card's place under it", (_, make, name) => {
    seed(make("a"));
    render(<ApprovalCard threadId={thread.thread_id} />);
    fireEvent.pointerDown(button(name));
    act(() => seed(make("b")));
    // A finger let go of clicks what is under it by then.
    fireEvent.pointerUp(button(name));
    fireEvent.click(button(name), { detail: 1 });
    expect(respondApproval).not.toHaveBeenCalled();
    // A screen reader's click has no pointer, and is for what is there.
    fireEvent.click(button(name));
    expect(respondApproval).toHaveBeenCalledTimes(1);
    respondApproval.mockClear();
    act(() => seed(make("b")));
    // Pressed from the start on what is there now, it answers that.
    fireEvent.pointerDown(button(name));
    fireEvent.click(button(name), { detail: 1 });
    expect(respondApproval).toHaveBeenCalledTimes(1);
    expect(respondApproval.mock.calls[0]?.slice(0, 2)).toEqual([thread.thread_id, "b"]);
  });

  it("does not send an answer that changed while the button was down", () => {
    const words = (text: string) =>
      act(() =>
        approvalDrafts.write(["host_atlas", thread.thread_id, "a"], {
          answers: [{ picked: [], text }],
          feedback: "",
        }),
      );
    seed(question("a"));
    words("Green");
    render(<ApprovalCard threadId={thread.thread_id} />);
    fireEvent.pointerDown(button("Send answer"));
    words("Purple");
    fireEvent.click(button("Send answer"), { detail: 1 });
    expect(respondApproval).not.toHaveBeenCalled();
    act(() => approvalDrafts.write(["host_atlas", thread.thread_id, "a"], null));
  });

  it("begun while an answer was on its way is not for the card that comes back", () => {
    const status = (now: "sending" | "error") =>
      act(() => {
        const log = getState().logs[thread.thread_id] ?? createThreadLog();
        store.setState({
          ...getState(),
          logs: { [thread.thread_id]: { ...log, approvals: { a: { status: now } } } },
        });
      });
    seed(command("a"));
    status("sending");
    render(<ApprovalCard threadId={thread.thread_id} />);
    fireEvent.pointerDown(button(/^Deny/));
    status("error");
    fireEvent.click(button(/^Deny/), { detail: 1 });
    expect(respondApproval).not.toHaveBeenCalled();
  });

  it("held on a saved copy answers nothing once the thread was read", () => {
    const cached = (is: boolean) =>
      act(() => {
        const log = getState().logs[thread.thread_id] ?? createThreadLog();
        store.setState({
          ...getState(),
          logs: { [thread.thread_id]: { ...log, cached: is } as typeof log },
        });
      });
    seed(command("a"));
    cached(true);
    render(<ApprovalCard threadId={thread.thread_id} />);
    const before = button(/^Approve/);
    before.focus();
    fireEvent.keyDown(before, { key: "Enter", code: "Enter" });
    cached(false);
    const now = button(/^Approve/);
    // Another button, which nobody put the focus on.
    expect(now).not.toBe(before);
    expect(document.activeElement).not.toBe(now);
    // Not even when the focus is there: the browser presses for no repeat.
    now.focus();
    expect(fireEvent.keyDown(now, { key: "Enter", code: "Enter", repeat: true })).toBe(false);
    expect(respondApproval).not.toHaveBeenCalled();
  });
});

describe("an approval's own options (ADR-253)", () => {
  const approval: ApprovalItem = {
    kind: "approval",
    itemId: "approval:s1",
    approvalId: "s1",
    approvalKind: "command",
    prompt: "cargo test",
    options: [
      {
        id: "allow_session",
        label: "Allow for this session: Bash(cargo test:*)",
        decision: "approve",
      },
    ],
  } as ApprovalItem;
  const remembered = { name: "Allow for this session: Bash(cargo test:*)" };

  it("remembers a permission from the card, and Approve stays for one call", () => {
    seed(approval);
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.click(screen.getByRole("button", remembered));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "s1",
      "approve",
      "allow_session",
    );
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "s1", "approve", undefined);
  });

  it("offers the same on the phone sheet", () => {
    seed(approval);
    render(
      <PhoneApprovalSheet
        thread={thread}
        hostName="atlas"
        approval={approval}
        onClose={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", remembered));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "s1",
      "approve",
      "allow_session",
    );
  });

  it("opens the phone sheet with the focus on the sheet, never on an answer", async () => {
    seed(approval);
    render(
      <PhoneApprovalSheet
        thread={thread}
        hostName="atlas"
        approval={approval}
        onClose={() => {}}
      />,
    );
    const sheet = await screen.findByRole("dialog");
    await waitFor(() => expect(sheet.contains(document.activeElement)).toBe(true));
    // Its first button would remember a permission.
    expect(document.activeElement?.closest("button")).toBeNull();
  });

  it("shows no control that does nothing when there is nothing to remember", () => {
    seed({ ...approval, options: [] });
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(
      [...container.querySelectorAll("button")].map((button) => button.textContent?.trim()),
    ).toEqual(["Deny", "Approve"]);
  });
});

/** What the message box gets once the approval is resolved. */
const leftOut = (approvalId: string) => {
  const draft = approvalDrafts.read([thread.host, thread.thread_id, approvalId]);
  return draft && wordsLeftOut(draft, false);
};

describe("an answer not sent yet (ADR-260)", () => {
  const question: ApprovalItem = {
    kind: "approval",
    itemId: "approval:d1",
    approvalId: "d1",
    approvalKind: "question",
    prompt: "Color?",
    options: [],
    questions: [colorQuestion, { ...colorQuestion, id: "second", question: "And the border?" }],
  };
  const field = () =>
    screen.getByRole("textbox", {
      name: "Answer to: Which color do you prefer?",
    }) as HTMLTextAreaElement;
  const sheet = () => (
    <PhoneApprovalSheet thread={thread} hostName="atlas" approval={question} onClose={() => {}} />
  );

  afterEach(() => approvalDrafts.write([thread.host, thread.thread_id, "d1"], null));

  it("is there when the phone's sheet opens again, and on the card", () => {
    seed(question);
    const view = render(sheet());
    fireEvent.change(field(), { target: { value: "dark green" } });
    view.unmount();
    const again = render(sheet());
    expect(field().value).toBe("dark green");
    again.unmount();
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(field().value).toBe("dark green");
  });

  it("keeps typed words under a picked suggestion, and sends the suggestion", () => {
    seed(question);
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.change(field(), { target: { value: "dark green" } });
    const [blue] = screen.getAllByRole("button", { name: /^Blue/ });
    const borders = screen.getAllByRole("button", { name: /^Red/ });
    fireEvent.click(blue as HTMLElement);
    expect(field().value).toBe("");
    fireEvent.click(borders[1] as HTMLElement);
    fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "d1",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "Blue", second: "Red" }),
    );
    // Unpicked: the words are back.
    fireEvent.click(blue as HTMLElement);
    expect(field().value).toBe("dark green");
  });

  it("is sent once, whatever is tapped while the phone's sheet closes", () => {
    const lone: ApprovalItem = { ...question, questions: [colorQuestion] };
    seed(lone);
    render(
      <PhoneApprovalSheet thread={thread} hostName="atlas" approval={lone} onClose={() => {}} />,
    );
    fireEvent.change(field(), { target: { value: "dark green" } });
    const send = screen.getByRole("button", { name: "Send answer" });
    const skip = screen.getByRole("button", { name: "Skip" });
    fireEvent.click(send);
    fireEvent.click(send);
    fireEvent.click(skip);
    expect(respondApproval).toHaveBeenCalledTimes(1);
  });

  it("goes to the message box once a Skip is answered", () => {
    seed(question);
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.change(field(), { target: { value: "dark green" } });
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    expect(leftOut("d1")).toBe("dark green");
  });

  it("keeps only the words its answer left out", () => {
    seed(question);
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const second = screen.getByRole("textbox", { name: "Answer to: And the border?" });
    fireEvent.change(field(), { target: { value: "dark green" } });
    fireEvent.change(second, { target: { value: "none" } });
    fireEvent.click(screen.getAllByRole("button", { name: /^Blue/ })[0] as HTMLElement);
    fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "d1",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "Blue", second: "none" }),
    );
    expect(leftOut("d1")).toBe("dark green");
  });

  it("is handed back after a Skip that did not go, also with the card gone", async () => {
    seed(question);
    let answer: (taken: boolean) => void = () => undefined;
    respondApproval.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        answer = resolve;
      }),
    );
    const view = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.change(field(), { target: { value: "dark green" } });
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    view.unmount();
    answer(false);
    await Promise.resolve();
    const kept = approvalDrafts.read([thread.host, thread.thread_id, "d1"]);
    expect(kept?.answers[0]?.text).toBe("dark green");
    expect(kept?.left).toBeUndefined();
  });
});

describe.each(["card", "phone sheet"])("typed words for a one-tap question, on the %s", (where) => {
  const question: ApprovalItem = {
    kind: "approval",
    itemId: "approval:w1",
    approvalId: "w1",
    approvalKind: "question",
    prompt: "Color: Which color do you prefer?",
    options: [],
    questions: [colorQuestion],
  };
  const show = () => {
    seed(question);
    render(
      where === "card" ? (
        <ApprovalCard threadId={thread.thread_id} shortcuts={false} />
      ) : (
        <PhoneApprovalSheet
          thread={thread}
          hostName="atlas"
          approval={question}
          onClose={() => {}}
        />
      ),
    );
  };
  const field = () => screen.getByRole("textbox") as HTMLTextAreaElement;
  const write = (value: string) => fireEvent.change(field(), { target: { value } });
  const send = () => screen.queryByRole("button", { name: "Send answer" });
  const answered = (answer: string) =>
    expect(respondApproval).toHaveBeenCalledExactlyOnceWith(
      thread.thread_id,
      "w1",
      "approve",
      JSON.stringify({ [colorQuestion.id]: answer }),
    );

  afterEach(() => {
    vi.unstubAllGlobals();
    setMultilineEnter(false);
    approvalDrafts.write([thread.host, thread.thread_id, "w1"], null);
  });

  it("shows Send once there are words, and sends every line of them", () => {
    show();
    expect(send()).toBeNull();
    write("  \n");
    expect(send()).toBeNull();
    write("dark green\nor teal");
    expect(field().value).toBe("dark green\nor teal");
    fireEvent.click(send() as HTMLElement);
    answered("dark green\nor teal");
  });

  it("keeps its room while it is measured, so what scrolls around it stays put", () => {
    // jsdom knows `field-sizing`; this is for a browser that does not.
    vi.stubGlobal("CSS", { escape: CSS.escape, supports: () => false });
    show();
    const element = field();
    const margins: string[] = [];
    Object.defineProperty(element, "offsetHeight", { get: () => 72 });
    Object.defineProperty(element, "scrollHeight", {
      get: () => {
        margins.push(element.style.marginBottom);
        return 92;
      },
    });
    write("one\ntwo\nthree");
    expect(margins).toEqual(["72px"]);
    expect(element.style.height).toBe("92px");
    expect(element.style.marginBottom).toBe("");
  });

  it("still answers with one tap on a suggestion while words are typed", () => {
    show();
    write("dark green");
    fireEvent.click(screen.getByRole("button", { name: /^Blue/ }));
    answered("Blue");
    // They were not sent: the message box gets them once this is answered.
    expect(leftOut("w1")).toBe("dark green");
  });

  it("hands back nothing that was sent", () => {
    show();
    write("dark green");
    fireEvent.click(send() as HTMLElement);
    answered("dark green");
    expect(leftOut("w1")).toBe("");
  });

  it("sends on a hardware Enter; Shift+Enter adds a line", () => {
    show();
    write("dark green");
    expect(fireEvent.keyDown(field(), { key: "Enter", code: "Enter", shiftKey: true })).toBe(true);
    expect(respondApproval).not.toHaveBeenCalled();
    expect(fireEvent.keyDown(field(), { key: "Enter", code: "Enter" })).toBe(false);
    answered("dark green");
  });

  it("adds a line on an on-screen keyboard's Enter", () => {
    show();
    write("dark green");
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(pointer: coarse)" }));
    expect(fireEvent.keyDown(field(), { key: "Enter", code: "" })).toBe(true);
    vi.unstubAllGlobals();
    expect(respondApproval).not.toHaveBeenCalled();
    fireEvent.click(send() as HTMLElement);
    answered("dark green");
  });

  it("follows the setting where Enter adds a line and Ctrl+Enter sends", () => {
    setMultilineEnter(true);
    show();
    write("dark green");
    expect(fireEvent.keyDown(field(), { key: "Enter", code: "Enter" })).toBe(true);
    expect(respondApproval).not.toHaveBeenCalled();
    fireEvent.keyDown(field(), { key: "Enter", code: "Enter", ctrlKey: true });
    answered("dark green");
  });

  it("leaves an IME's confirming Enter alone, Safari's keyCode 229 included", () => {
    show();
    write("にほんご");
    fireEvent.keyDown(field(), { key: "Enter", code: "Enter", isComposing: true });
    fireEvent.keyDown(field(), { key: "Enter", code: "Enter", isComposing: false, keyCode: 229 });
    expect(respondApproval).not.toHaveBeenCalled();
    expect(field().value).toBe("にほんご");
  });
});

describe("ApprovalCard answers (ADR-156)", () => {
  it("does not keep planning on an IME's confirming Enter", () => {
    seed({
      kind: "approval",
      itemId: "approval:p2",
      approvalId: "p2",
      approvalKind: "plan",
      prompt: "1. Write it.",
      options: [],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const field = screen.getByRole("textbox", { name: "What should change? (optional)" });
    fireEvent.change(field, { target: { value: "もっと短く" } });
    fireEvent.keyDown(field, { key: "Enter", code: "Enter", isComposing: false, keyCode: 229 });
    expect(respondApproval).not.toHaveBeenCalled();
    fireEvent.keyDown(field, { key: "Enter", code: "Enter" });
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "p2", "deny", "もっと短く");
  });

  it("answers a lone question with one tap on a suggestion", () => {
    seed({
      kind: "approval",
      itemId: "approval:q1",
      approvalId: "q1",
      approvalKind: "question",
      prompt: "Color: Which color do you prefer?",
      options: [
        { id: "Red", label: "Red" },
        { id: "Blue", label: "Blue" },
      ],
      questions: [colorQuestion],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Which color do you prefer?")).toBeTruthy();
    expect(screen.getByText("Write red")).toBeTruthy();
    expect(screen.queryByText("Always allow")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^Blue/ }));
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q1",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "Blue" }),
    );
  });

  it("sends the person's own words, and every question's answer at once", () => {
    seed({
      kind: "approval",
      itemId: "approval:q2",
      approvalId: "q2",
      approvalKind: "question",
      prompt: "Color: Which color do you prefer?\nName?",
      options: [],
      questions: [
        colorQuestion,
        {
          id: "Name?",
          header: null,
          question: "Name?",
          options: [
            { label: "a.txt", description: null },
            { label: "b.txt", description: null },
          ],
          multi_select: true,
        },
      ],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const send = screen.getByRole("button", { name: "Send answer" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(
      screen.getByRole("textbox", { name: "Answer to: Which color do you prefer?" }),
      {
        target: { value: "dark green" },
      },
    );
    fireEvent.click(screen.getByRole("button", { name: "a.txt" }));
    fireEvent.click(screen.getByRole("button", { name: "b.txt" }));
    expect(send.disabled).toBe(false);
    fireEvent.click(send);
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q2",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "dark green", "Name?": ["a.txt", "b.txt"] }),
    );
  });

  it("skips a question as a denial", () => {
    seed({
      kind: "approval",
      itemId: "approval:q3",
      approvalId: "q3",
      approvalKind: "question",
      prompt: "Color?",
      options: [],
      questions: [{ ...colorQuestion, options: [] }],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "q3", "deny", undefined);
  });

  it("names a picked suggestion by its id, so a masked label still answers (Opus P2 r5)", () => {
    seed({
      kind: "approval",
      itemId: "approval:q5",
      approvalId: "q5",
      approvalKind: "question",
      prompt: "Which key?\nWhich files?",
      options: [],
      questions: [
        {
          id: "q1",
          header: null,
          question: "Which key?",
          options: [
            { id: "q1.o1", label: "[redacted]", description: null },
            { id: "q1.o2", label: "none", description: null },
          ],
          multi_select: false,
        },
        {
          id: "q2",
          header: null,
          question: "Which files?",
          options: [
            { id: "q2.o1", label: "[redacted].txt", description: null },
            { id: "q2.o2", label: "b.txt", description: null },
          ],
          multi_select: true,
        },
      ],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.click(screen.getByRole("button", { name: "[redacted]" }));
    fireEvent.click(screen.getByRole("button", { name: "[redacted].txt" }));
    fireEvent.click(screen.getByRole("button", { name: "b.txt" }));
    fireEvent.change(screen.getByRole("textbox", { name: "Answer to: Which files?" }), {
      target: { value: "c.txt" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q5",
      "approve",
      JSON.stringify({ q1: "q1.o1", q2: ["q2.o1", "q2.o2", "c.txt"] }),
    );
  });

  it("answers by id from the phone sheet too, with one tap on a lone question", () => {
    const approval: ApprovalItem = {
      kind: "approval",
      itemId: "approval:q6",
      approvalId: "q6",
      approvalKind: "question",
      prompt: "Which key?",
      options: [
        { id: "q1.o1", label: "[redacted]" },
        { id: "q1.o2", label: "none" },
      ],
      questions: [
        {
          id: "q1",
          header: null,
          question: "Which key?",
          options: [
            { id: "q1.o1", label: "[redacted]", description: null },
            { id: "q1.o2", label: "none", description: null },
          ],
          multi_select: false,
        },
      ],
    };
    seed(approval);
    render(
      <PhoneApprovalSheet
        thread={thread}
        hostName="atlas"
        approval={approval}
        onClose={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "[redacted]" }));
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q6",
      "approve",
      JSON.stringify({ q1: "q1.o1" }),
    );
  });

  it("answers a question without structure in plain text (Codex)", () => {
    seed({
      kind: "approval",
      itemId: "approval:q4",
      approvalId: "q4",
      approvalKind: "question",
      prompt: "Which branch?",
      options: [{ id: "main", label: "main" }],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "release" } });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "q4", "approve", "release");
  });

  it("shows a plan as Markdown with approve and keep planning", () => {
    seed({
      kind: "approval",
      itemId: "approval:p1",
      approvalId: "p1",
      approvalKind: "plan",
      prompt: "# Plan: create x.txt\n\n1. Write it.",
      options: [],
    });
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(container.querySelector("[data-approval-plan] h1")?.textContent).toBe(
      "Plan: create x.txt",
    );
    fireEvent.change(screen.getByRole("textbox", { name: "What should change? (optional)" }), {
      target: { value: "also mention the size" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Keep planning" }));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "p1",
      "deny",
      "also mention the size",
    );
    fireEvent.click(screen.getByRole("button", { name: "Approve plan" }));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "p1", "approve", undefined);
  });
});

describe("ApprovalCard options and asker", () => {
  it("sends each option's own decision: Deny denies and Cancel cancels", () => {
    seed({
      kind: "approval",
      itemId: "approval:c1",
      approvalId: "c1",
      approvalKind: "command",
      prompt: "rm -rf build",
      options: [
        { id: "accept", label: "Approve", decision: "approve" },
        { id: "decline", label: "Deny", decision: "deny" },
        { id: "cancel", label: "Cancel", decision: "cancel" },
      ],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const option = (label: string) =>
      screen
        .getAllByRole("button", { name: label })
        .find((button) => !button.hasAttribute("data-approval-action")) as HTMLButtonElement;
    fireEvent.click(option("Cancel"));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "c1", "cancel", "cancel");
    fireEvent.click(option("Deny"));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "c1", "deny", "decline");
  });

  it("never approves an older daemon's Deny or Cancel option, which names no decision", () => {
    seed({
      kind: "approval",
      itemId: "approval:c2",
      approvalId: "c2",
      approvalKind: "command",
      prompt: "rm -rf build",
      options: [
        { id: "accept", label: "Approve" },
        { id: "decline", label: "Deny" },
        { id: "cancel", label: "Cancel" },
      ],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const option = (label: string) =>
      screen
        .getAllByRole("button", { name: label })
        .find((button) => !button.hasAttribute("data-approval-action")) as HTMLButtonElement;
    fireEvent.click(option("Deny"));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "c2", "deny", "decline");
    fireEvent.click(option("Cancel"));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "c2", "cancel", "cancel");
    fireEvent.click(option("Approve"));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "c2", "approve", "accept");
  });

  it("names the asking child's harness, computer and folder, not the parent's", () => {
    const child = {
      subagent_id: "sa_child",
      parent_thread_id: thread.thread_id,
      child_thread_id: "thr_child",
      task: "Run the migrations",
      harness: "codex",
      host: "host_studio",
      workspace_path: "/srv/api",
      state: "awaiting_approval",
      remote: {
        machine_id: null,
        machine_name: "Studio",
        reachable: true,
        last_seen: null,
      },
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
    seed({
      kind: "approval",
      itemId: "approval:r1",
      approvalId: "r1",
      approvalKind: "command",
      prompt: "[Subagent] npm run migrate",
      options: [],
      subagentId: "sa_child",
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const heading = document.querySelector(".q-ask-h .t")?.textContent ?? "";
    expect(heading).toContain("Codex");
    expect(heading).toContain("Studio");
    expect(heading).not.toContain("atlas");
    expect(screen.getByText("/srv/api")).toBeTruthy();
    expect(screen.queryByText("~/site")).toBeNull();
    expect(screen.queryByText("/home/you/site")).toBeNull();
  });

  it("leaves out what is not known yet about the asker", () => {
    subagentStore.setState({ ...subagentStore.getState(), byThread: {} });
    seed({
      kind: "approval",
      itemId: "approval:r2",
      approvalId: "r2",
      approvalKind: "command",
      prompt: "[Subagent] npm test",
      options: [],
      subagentId: "sa_unknown",
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const heading = document.querySelector(".q-ask-h .t")?.textContent ?? "";
    expect(heading).not.toContain("Claude");
    expect(heading).not.toContain("atlas");
    expect(document.querySelector(".q-ask-sub")).toBeNull();
  });
});

describe("ApprovalCard after an answer was cut off (ADR-210)", () => {
  const command: ApprovalItem = {
    kind: "approval",
    itemId: "approval:c1",
    approvalId: "c1",
    approvalKind: "command",
    prompt: "pnpm test",
    options: [],
    questions: [],
    subagentId: null,
    nativeSubagent: null,
  };

  function seedState(status: "sending" | "unclear" | "pending", online: boolean): void {
    seed(command);
    const state = getState();
    const log = state.logs[thread.thread_id];
    if (!log) throw new Error("seeded log");
    store.setState({
      ...state,
      connection: { ...state.connection, status: online ? "online" : "connecting" },
      logs: { [thread.thread_id]: { ...log, approvals: { c1: { status } } } },
    });
  }

  const decisionButtons = (container: HTMLElement) => [
    screen.getByRole("button", { name: "Deny" }) as HTMLButtonElement,
    container.querySelector('[data-approval-action="approve"]') as HTMLButtonElement,
  ];

  for (const status of ["unclear", "sending"] as const) {
    it(`says an answer left ${status} may already have arrived while offline, with the controls off`, () => {
      seedState(status, false);
      const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
      expect(container.querySelector("[data-approval-unclear]")?.textContent).toBe(
        "Your answer may not have been sent. This card clears if it arrived; answer again if it stays.",
      );
      // "Nothing runs until you do" would not be true.
      expect(screen.queryByText(/Nothing runs until you do/)).toBeNull();
      for (const button of decisionButtons(container)) expect(button.disabled).toBe(true);
    });
  }

  it("still says nothing runs while offline when no answer went out", () => {
    seedState("pending", false);
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText(/Nothing runs until you do/)).toBeTruthy();
    expect(container.querySelector("[data-approval-unclear]")).toBeNull();
    for (const button of decisionButtons(container)) expect(button.disabled).toBe(true);
  });

  it("stays answerable through a blip, and not once the drop lasts (ADR-297)", () => {
    vi.useFakeTimers();
    try {
      seedState("pending", true);
      const state = getState();
      store.setState({
        ...state,
        connection: { ...state.connection, status: "degraded", downSince: Date.now() },
      });
      const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
      for (const button of decisionButtons(container)) expect(button.disabled).toBe(false);
      act(() => {
        vi.advanceTimersByTime(3_000);
      });
      for (const button of decisionButtons(container)) expect(button.disabled).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets an unclear card be answered again once connected", () => {
    seedState("unclear", true);
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(container.querySelector("[data-approval-unclear]")).toBeTruthy();
    const [, approve] = decisionButtons(container);
    expect(approve?.disabled).toBe(false);
    if (approve) fireEvent.click(approve);
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "c1", "approve", undefined);
  });
});
