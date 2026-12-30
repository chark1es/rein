// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const answerApproval = vi.hoisted(() => vi.fn(async () => true));
vi.mock("@/lib/answerApproval", async (original) => ({
  ...(await original<typeof import("@/lib/answerApproval")>()),
  answerApproval,
}));
// It asks the computer for its snooze options once the connection is up.
vi.mock("@/features/threads/lifecycleSettings", async (original) => ({
  ...(await original<typeof import("@/features/threads/lifecycleSettings")>()),
  useLifecycleSettingsLoader: () => undefined,
}));
// The answer fields load lazily in the app; here they are there at once.
vi.mock("@/components/thread/lazyAnswers", async () => ({
  ...(await import("@/components/thread/ApprovalAnswer")),
}));

import { ApprovalCard } from "@/components/thread/ApprovalCard";
import { ComposerMenu } from "@/components/thread/ComposerMenu";
import { GuestRequestCard } from "@/components/thread/GuestRequestCard";
import { focusOnOpen } from "@/features/composer/autofocus";
import { McpApprovalCard } from "@/features/mcp/McpApprovalCard";
import { applyMcpEvent, resetMcpStore } from "@/features/mcp/store";
import { closeThreadFind, openThreadFind } from "@/features/threadFind/store";
import type { HostSummary, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { approvalDrafts } from "@/lib/sideDrafts";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { coverApproval, installApprovalInSight, makeApprovalLong } from "@/test/inSight";
import { installPopupStubs } from "@/test/popups";
import { useKeyboardShortcuts } from "./use-keyboard-shortcuts";

await ensureNamespaces(["thread", "composer", "library", "shell"]);

const initial = getState();
const approve = { key: "Enter", code: "Enter", ctrlKey: true };
const deny = { key: "Backspace", code: "Backspace", ctrlKey: true };

const item = (approvalKind: ApprovalItem["approvalKind"]): ApprovalItem => ({
  kind: "approval",
  itemId: "i",
  approvalId: "ap",
  approvalKind,
  prompt: "rm -rf build",
  options: [],
});

/** Opens t1 with `approval` waiting in it, or with none. */
function seed(approval: ApprovalItem | null, log: Partial<ThreadLog> = {}): void {
  const turn = {
    id: "turn",
    startedAt: "",
    status: "running" as const,
    usage: null,
    changes: null,
  };
  act(() =>
    store.setState({
      ...getState(),
      connection: { ...getState().connection, status: "online" },
      hosts: { host: { host_id: "host", name: "atlas", online: true } as HostSummary },
      threads: {
        t1: {
          thread_id: "t1",
          host: "host",
          harness: "claude_code",
          title: "T",
          workspace_path: "/w",
          waits: [],
        } as unknown as ThreadSummary,
      },
      logs: {
        t1: {
          ...createThreadLog(),
          loaded: true,
          turns: [{ ...turn, items: approval ? [approval] : [] }],
          ...log,
        },
      },
      ui: {
        ...getState().ui,
        route: { kind: "thread", threadId: "t1" },
        newThreadOpen: false,
        paletteOpen: false,
        shortcutsOpen: false,
      },
    }),
  );
}
const setUi = (ui: Partial<ReturnType<typeof getState>["ui"]>) =>
  act(() => store.setState({ ...getState(), ui: { ...getState().ui, ...ui } }));

/** The open thread's card and message box, and what may be on the page beside them. */
function Page({ box = "one" }: { box?: string }) {
  useKeyboardShortcuts();
  return (
    <main>
      <ApprovalCard threadId="t1" />
      <fieldset data-composer-thread="t1">
        <textarea key={box} aria-label="message" />
        <button type="button">Remove chip</button>
      </fieldset>
      <div className="q-stream">
        <button type="button" aria-expanded={false}>
          Tool call
        </button>
        <button type="button">Copy reply</button>
      </div>
      <input aria-label="find" />
      {/* biome-ignore lint/a11y/useSemanticElements: the code editor's field is a div, as this one */}
      <div role="textbox" tabIndex={0} aria-label="editor" />
      <div className="terminal-surface">
        <button type="button" aria-label="shell" />
      </div>
    </main>
  );
}
const message = () => screen.getByLabelText<HTMLTextAreaElement>("message");

/** Presses a chord wherever the focus is, as a keyboard does. */
const press = (chord: typeof approve) =>
  fireEvent.keyDown(document.activeElement ?? document.body, chord);

beforeAll(() => {
  installPopupStubs();
  installApprovalInSight();
});
beforeEach(() => answerApproval.mockClear());
afterEach(() => {
  cleanup();
  closeThreadFind();
  approvalDrafts.write(["host", "t1", "ap"], null);
  store.setState(initial);
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

describe("the approve and deny shortcuts", () => {
  it("answer the approval on screen, from nowhere, from its card or from what only unfolds", () => {
    seed(item("command"));
    render(<Page />);
    press(approve);
    expect(answerApproval).toHaveBeenLastCalledWith("t1", "ap", "approve");
    screen.getByRole("button", { name: "Tool call" }).focus();
    press(deny);
    expect(answerApproval).toHaveBeenLastCalledWith("t1", "ap", "deny");
    screen.getByRole("button", { name: /^Deny/ }).focus();
    press(deny);
    expect(answerApproval).toHaveBeenCalledTimes(3);
  });

  it("do nothing from any other button, whatever it is made of", () => {
    seed(item("command"));
    render(
      <>
        <Page />
        <aside>
          <form>
            <button type="submit">Send</button>
          </form>
          <button type="button" aria-haspopup="menu" aria-expanded={false}>
            More
          </button>
        </aside>
      </>,
    );
    for (const name of ["Send", "More", "Remove chip", "Copy reply"]) {
      screen.getByRole("button", { name }).focus();
      press(approve);
      press(deny);
      expect(answerApproval, name).not.toHaveBeenCalled();
    }
  });

  it("do nothing while something lies over the command, or the browser cannot say", () => {
    seed(item("command"));
    render(<Page />);
    const notice = document.body.appendChild(document.createElement("div"));
    coverApproval(notice);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    coverApproval(null);
    const ask = document.elementFromPoint;
    Reflect.deleteProperty(document, "elementFromPoint");
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    document.elementFromPoint = ask;
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("approve a long command only once all of it was scrolled into view", () => {
    seed(item("command"));
    render(<Page />);
    // The box shows 60 of 170 pixels.
    const scroll = makeApprovalLong(170);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    // At the end, but past lines that never showed.
    scroll(110);
    press(approve);
    scroll(0);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    scroll(55);
    // Read by now, wherever the box is scrolled.
    scroll(0);
    press(approve);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "approve");
  });

  it("approve no plan with a table that goes on past its side, whatever was seen below", () => {
    seed(item("plan"));
    render(<Page />);
    const table = document.createElement("div");
    table.style.overflowX = "auto";
    const wide = (width: number) => {
      Object.defineProperty(table, "scrollWidth", { configurable: true, value: width });
      Object.defineProperty(table, "clientWidth", { configurable: true, value: 300 });
    };
    wide(900);
    document.querySelector("[data-approval-asks]")?.append(table);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    wide(300);
    press(approve);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "approve");
  });

  it("take no line for read that never showed, whatever the box became since", () => {
    seed(item("command"));
    render(<Page />);
    // Straight to the end of 300 pixels, and then a wider window: 100, of which the
    // box shows the last 60.
    makeApprovalLong(300)(240);
    const scroll = makeApprovalLong(100);
    scroll(40);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    scroll(0);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("take no line for read that something lay over", () => {
    seed(item("command"));
    render(<Page />);
    const scroll = makeApprovalLong(110);
    coverApproval(document.body.appendChild(document.createElement("div")));
    scroll(50);
    coverApproval(null);
    scroll(0);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    scroll(50);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("count the first lines as the wheel leaves them", () => {
    seed(item("command"));
    render(<Page />);
    const scroll = makeApprovalLong(110);
    fireEvent.wheel(screen.getByText("rm -rf build"));
    scroll(50);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("deny a long command, and leave its button as it is, with lines still below", () => {
    seed(item("command"));
    render(<Page />);
    makeApprovalLong(170);
    press(deny);
    expect(answerApproval).toHaveBeenLastCalledWith("t1", "ap", "deny");
    // The button passes on which option it is; Approve is none.
    fireEvent.click(screen.getByRole("button", { name: /^Approve/ }));
    expect(answerApproval).toHaveBeenLastCalledWith("t1", "ap", "approve", undefined);
  });

  it.each(["message", "find", "editor", "shell"])(
    "never act from a field (%s), empty as it is",
    (label) => {
      seed(item("command"));
      render(<Page />);
      screen.getByLabelText(label).focus();
      press(approve);
      press(deny);
      expect(answerApproval).not.toHaveBeenCalled();
    },
  );

  it("never act from an empty box that was typed in before its pane was drawn again", () => {
    seed(item("command"));
    const view = render(<Page box="before" />);
    fireEvent.change(message(), { target: { value: "words" } });
    fireEvent.change(message(), { target: { value: "" } });
    // The right panel is maximized and restored: a new box, with no past.
    view.rerender(<Page box="after" />);
    message().focus();
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
  });

  it("never act under a draft, whatever in it has the focus", () => {
    seed(item("command"));
    render(<Page />);
    setUi({ newThreadOpen: true });
    screen.getByRole("button", { name: "Remove chip" }).focus();
    press(approve);
    press(deny);
    expect(answerApproval).not.toHaveBeenCalled();
  });

  it("neither deny a plan nor send its feedback from the find bar", () => {
    seed(item("plan"));
    render(<Page />);
    const feedback = screen.getByRole("textbox", { name: "What should change? (optional)" });
    fireEvent.change(feedback, { target: { value: "shorter" } });
    act(() => openThreadFind("t1"));
    screen.getByLabelText("find").focus();
    // Not taken either: the browser deletes the word.
    expect(press(deny)).toBe(true);
    // Nor with the focus out of the bar while it is open.
    act(() => (document.activeElement as HTMLElement).blur());
    press(deny);
    expect(answerApproval).not.toHaveBeenCalled();
    act(() => closeThreadFind());
    press(deny);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("leave a plan's feedback its own key", () => {
    seed(item("plan"));
    render(<Page />);
    const feedback = screen.getByRole("textbox", { name: "What should change? (optional)" });
    feedback.focus();
    fireEvent.change(feedback, { target: { value: "shorter" } });
    press(deny);
    expect(answerApproval).not.toHaveBeenCalled();
    press({ key: "Enter", code: "Enter", ctrlKey: true });
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "deny", "shorter");
  });

  it.each([
    ['<div role="dialog" aria-modal="true"></div>'],
    ['<div role="dialog" data-open></div>'],
    ['<div role="menu" data-open></div>'],
    ['<div role="listbox" data-open></div>'],
  ])("never act under an open layer: %s", (layer) => {
    seed(item("command"));
    render(<Page />);
    document.body.insertAdjacentHTML("beforeend", layer);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
  });

  it("leave a guest's message, and any other card over the message box, its own keys", () => {
    const guestRequests = [
      { request_id: "g1", text: "Add dark mode", created_at: "2026-01-01T00:00:00Z" },
    ] as unknown as ThreadLog["guestRequests"];
    seed(item("command"), { guestRequests });
    render(
      <>
        <Page />
        <GuestRequestCard threadId="t1" />
        <div className="q-dock-above">
          <div>
            <button type="button">A kind of its own</button>
          </div>
        </div>
      </>,
    );
    for (const name of ["Send", "Dismiss", "A kind of its own"]) {
      screen.getByRole("button", { name }).focus();
      press(approve);
      press(deny);
      expect(answerApproval, name).not.toHaveBeenCalled();
    }
    act(() => (document.activeElement as HTMLElement).blur());
    press(approve);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "approve");
  });

  it("leave the floating card of a shared tool its own keys", () => {
    seed(item("command"));
    resetMcpStore();
    render(
      <>
        <Page />
        <McpApprovalCard />
      </>,
    );
    act(() =>
      applyMcpEvent({
        type: "mcp_share_approval_requested",
        approval: {
          approval_id: "mcp",
          machine: "atlas",
          server: "github",
          tool: "delete_repo",
          arguments_preview: "{}",
          requested_at: new Date().toISOString(),
          expires_at: new Date(Date.now() + 600_000).toISOString(),
        },
      }),
    );
    for (const name of ["Approve once", "Not now"]) {
      screen.getByRole("button", { name }).focus();
      press(approve);
      press(deny);
    }
    expect(answerApproval).not.toHaveBeenCalled();
    // The thread's own card still takes them.
    screen.getByRole("button", { name: /^Approve(?! once)/ }).focus();
    press(approve);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "approve");
    act(() => resetMcpStore());
  });

  it.each([false, true])("never act under the message box's suggestions (phone: %s)", (isPhone) => {
    seed(item("command"));
    const view = render(
      <>
        <Page />
        <ComposerMenu
          kind="file"
          rows={[{ kind: "file", id: "a.ts", path: "a.ts" }]}
          activeIndex={0}
          anchor={{ left: 0, bottom: 0 }}
          loading={false}
          error={null}
          workspaceName="w"
          query=""
          isPhone={isPhone}
          indexedCount={1}
          truncated={false}
          listId="list"
          onSelect={() => undefined}
          onHighlight={() => undefined}
          onClose={() => undefined}
        />
      </>,
    );
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    // Nor does Escape hand the keyboard to the approval beneath them.
    message().focus();
    fireEvent.keyDown(message(), { key: "Escape" });
    expect(document.activeElement).toBe(message());
    message().blur();
    view.rerender(<Page />);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it.each<[string, Partial<ThreadLog>]>([
    ["is being answered", { approvals: { ap: { status: "sending" } } }],
    ["was answered", { approvals: { ap: { status: "resolved" } } }],
    ["is a saved copy", { cached: true }],
  ])("never act on a card that %s", (_, log) => {
    seed(item("command"), log);
    render(<Page />);
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
  });

  it("never act on a card that is not on screen, or cannot be answered now", () => {
    seed(item("command"));
    const view = render(<Page />);
    view.container.querySelector("main")?.setAttribute("inert", "");
    press(approve);
    view.container.querySelector("main")?.removeAttribute("inert");
    act(() =>
      store.setState({
        ...getState(),
        connection: { ...getState().connection, status: "offline" },
      }),
    );
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
  });
});

describe("Escape in the message box", () => {
  it("hands the keyboard to an approval that waits", () => {
    seed(item("command"));
    render(<Page />);
    message().focus();
    press(approve);
    expect(answerApproval).not.toHaveBeenCalled();
    fireEvent.keyDown(message(), { key: "Escape" });
    expect(document.activeElement).toBe(document.body);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(1);
  });

  it("changes nothing with no approval waiting, nor in a field that is not the thread's", () => {
    seed(null);
    render(<Page />);
    message().focus();
    fireEvent.keyDown(message(), { key: "Escape" });
    expect(document.activeElement).toBe(message());
    seed(item("command"));
    screen.getByLabelText("find").focus();
    fireEvent.keyDown(screen.getByLabelText("find"), { key: "Escape" });
    expect(document.activeElement).toBe(screen.getByLabelText("find"));
  });
});

it("answers from a thread that was only opened, whose caret rein put in the box", () => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(pointer: fine)",
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  }));
  seed(null);
  render(<Page />);
  fireEvent.pointerDown(document.body);
  focusOnOpen(message);
  expect(document.activeElement).toBe(message());
  seed(item("command"));
  expect(document.activeElement).toBe(document.body);
  press(approve);
  expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "ap", "approve");
});

// Last in the file: the chords remember the time it pretends to be.
it("the chords answer no request that took another's place a moment ago", () => {
  const now = vi.spyOn(performance, "now");
  try {
    const at = performance.now() + 60_000;
    now.mockReturnValue(at);
    seed({ ...item("command"), approvalId: "quick_1" });
    render(<Page />);
    now.mockReturnValue(at + 1_000);
    press(approve);
    // The second of two quick presses, after the first was answered.
    seed({ ...item("command"), approvalId: "quick_2" });
    now.mockReturnValue(at + 1_200);
    press(approve);
    press(deny);
    expect(answerApproval.mock.calls).toEqual([["t1", "quick_1", "approve"]]);
    now.mockReturnValue(at + 1_900);
    press(approve);
    expect(answerApproval).toHaveBeenLastCalledWith("t1", "quick_2", "approve");
    // Another device answered it just as this one was pressed.
    seed({ ...item("command"), approvalId: "quick_3" });
    now.mockReturnValue(at + 1_950);
    press(approve);
    expect(answerApproval).toHaveBeenCalledTimes(2);
  } finally {
    now.mockRestore();
  }
});
