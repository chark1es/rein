// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { HostSummary, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { createThreadLog } from "@/lib/store/projection";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    forkThread: vi.fn(async () => true),
    interruptThread: vi.fn(async () => {}),
  };
});

import { rememberProject } from "@/features/projects/store";
import { forkThread, getState, interruptThread, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { setTitlebarTint } from "@/lib/theme/appearance";
import { ThreadContextBar } from "./ThreadContextBar";
import { ThreadHeader, ViewCluster } from "./ThreadHeader";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.threadPane);

const summary: ThreadSummary = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Fix the parser",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "done",
  placed_by_user: false,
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
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
  queued_count: 0,
  queue_revision: 0,
  steer: false,
  resume_at: null,
  limit: null,
  ttft_ms: null,
  context_window: null,
  context_fill_percent: null,
  rewind: "handoff",
  file_rewind: false,
};

function turn(overrides: Partial<StreamTurn> = {}): StreamTurn {
  return {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: "item_1",
        role: "assistant",
        text: "Fixed the parser.",
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
    ...overrides,
  };
}

function renderHeader(turns: StreamTurn[], thread: ThreadSummary = summary) {
  store.setState({
    ...getState(),
    threads: { thread_1: thread },
    logs: { thread_1: { ...createThreadLog(), loaded: true, turns } },
    ui: {
      ...getState().ui,
      route: { kind: "thread", threadId: "thread_1" },
      paletteOpen: false,
    },
  });
  render(<ThreadHeader summary={thread} host={undefined} onBack={() => {}} />);
}

async function openMenu() {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Thread actions" }));
  });
}

beforeAll(installPopupStubs);

describe("ThreadHeader fork from latest turn", () => {
  afterEach(() => {
    cleanup();
    vi.mocked(forkThread).mockClear();
  });

  it("is disabled while the newest turn is running", async () => {
    renderHeader([turn({ status: "running" })]);
    await openMenu();
    const item = await screen.findByRole("menuitem", { name: "Fork from latest turn" });
    expect(item.getAttribute("data-disabled")).not.toBeNull();
    fireEvent.click(item);
    expect(forkThread).not.toHaveBeenCalled();
  });

  it("forks the latest settled turn", async () => {
    renderHeader([turn()]);
    await openMenu();
    const item = await screen.findByRole("menuitem", { name: "Fork from latest turn" });
    expect(item.getAttribute("data-disabled")).toBeNull();
    fireEvent.click(item);
    await waitFor(() => expect(forkThread).toHaveBeenCalledWith("thread_1", "turn_1"));
  });
});

describe("ThreadHeader menu on phone", () => {
  afterEach(() => {
    cleanup();
    stubPhoneLayout(false);
  });

  it("keeps the menu scoped to thread actions", async () => {
    stubPhoneLayout(true);
    renderHeader([turn()]);
    await openMenu();
    expect(await screen.findByRole("menuitem", { name: /Rename/ })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: /Toggle theme|Open hosts/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Open in IDE/ })).toBeNull();
  });
});

describe("ThreadHeader menu for a chat", () => {
  afterEach(cleanup);

  it("offers Git only for a thread in a project", async () => {
    renderHeader([turn()]);
    await openMenu();
    expect(await screen.findByRole("menuitem", { name: /Commit, push and PR/ })).toBeTruthy();
    cleanup();

    renderHeader([turn()], { ...summary, chat: true });
    await openMenu();
    expect(await screen.findByRole("menuitem", { name: /Rename/ })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: /Toggle theme|Open hosts/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Commit, push and PR/ })).toBeNull();
  });
});

/** What a truncating label shows, without its tooltip's copy of the text. */
function shown(selector: string): string[] {
  return [...document.querySelectorAll(`${selector} .truncate`)].map(
    (node) => node.textContent ?? "",
  );
}

describe("ThreadHeader breadcrumb", () => {
  afterEach(cleanup);

  it("reads project / title on one line, like T3 Code", () => {
    renderHeader([turn()], { ...summary, workspace_path: "/src/rein", branch: "main" });
    const header = document.querySelector("header");
    expect(shown(".q-th-crumb")).toEqual(["rein", "Fix the parser"]);
    expect(header?.querySelector(".q-th-crumb > .q-sep")?.textContent).toBe("/");
    expect(shown("h1")).toEqual(["Fix the parser"]);
    // Host, harness, model and branch no longer sit under the title.
    expect(header?.textContent).not.toContain("claude-sonnet");
    expect(header?.textContent).not.toContain("main");
    expect(header?.textContent).not.toContain("host_1");
  });

  it("names the project as the sidebar does, and a chat as Chats", () => {
    rememberProject(
      {
        id: "project_1",
        host: "host_1",
        path: "/src/rein",
        name: "Harness",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      },
      LOCAL_MACHINE,
    );
    renderHeader([turn()], { ...summary, workspace_path: "/src/rein" });
    expect(shown(".q-th-crumb .proj")).toEqual(["Harness"]);
    cleanup();

    renderHeader([turn()], { ...summary, chat: true, workspace_path: "/home/me/rein/chats/hi" });
    expect(shown(".q-th-crumb .proj")).toEqual(["Chats"]);
  });
});

describe("ThreadContextBar", () => {
  afterEach(cleanup);

  it("shows the host and harness, and the branch when there is one", () => {
    render(<ThreadContextBar summary={{ ...summary, branch: "main" }} host={undefined} />);
    expect(shown(".q-ctx-foot .hst")).toEqual(["host_1"]);
    expect(document.querySelector(".q-ctx-foot .hn")?.textContent).toContain("Claude Code");
    expect(shown(".q-ctx-foot .br")).toEqual(["main"]);
    cleanup();

    render(<ThreadContextBar summary={summary} host={undefined} />);
    expect(document.querySelector(".q-ctx-foot .br")).toBeNull();
  });

  it("is one row: where it runs, the stats, the context meter and the branch", () => {
    // The desktop dock used to stack the usage stats in a second row under
    // this one; now both live in this row and nowhere else.
    const running: ThreadSummary = {
      ...summary,
      branch: "feat/footer",
      usage: { ...summary.usage, input_tokens: 9_000, output_tokens: 3_400, tps: 42 },
      ttft_ms: 640,
      context_window: 200_000,
      context_tokens: 80_000,
    };
    const before = getState().threads;
    act(() =>
      store.setState({ ...getState(), threads: { ...before, [running.thread_id]: running } }),
    );
    try {
      render(<ThreadContextBar summary={running} host={undefined} />);
      const rows = document.querySelectorAll(".q-ctx-foot");
      expect(rows).toHaveLength(1);
      const row = rows[0] as HTMLElement;
      expect(
        Array.from(
          row.querySelectorAll(":scope > :not([data-slot='tooltip-content'], .q-sep)"),
        ).map((child) => child.classList[0]),
      ).toEqual(["hst", "hn", "q-foot-stats", "q-ctxmeter", "br"]);
      expect(row.querySelector('[data-stat="tokens"]')?.textContent).toBe("12.4K tokens");
      expect(row.querySelector(".q-ctxmeter")?.textContent).toContain("80K / 200K");
      expect(document.querySelector(".q-usage-foot")).toBeNull();
    } finally {
      act(() => store.setState({ ...getState(), threads: before }));
    }
  });
});

describe("ViewCluster", () => {
  afterEach(cleanup);

  it("keeps focus on the view tabs when a key switches the view and remounts them", async () => {
    store.setState({
      ...getState(),
      ui: { ...getState().ui, layout: { ...getState().ui.layout, view: "thread" } },
    });
    const { unmount } = render(<ViewCluster />);
    const thread = screen.getByRole("tab", { name: "Thread" });
    thread.focus();
    await act(async () => {
      fireEvent.keyDown(thread, { key: "ArrowRight" });
    });
    expect(getState().ui.layout.view).toBe("ide");
    // The IDE pane mounts its own cluster in place of the thread header's.
    unmount();
    render(<ViewCluster />);
    expect(document.activeElement).toBe(screen.getByRole("tab", { name: "IDE" }));
  });
});

describe("the title bar tint (ADR-150)", () => {
  afterEach(() => {
    cleanup();
    setTitlebarTint(false);
    stubPhoneLayout(false);
  });

  function withColor() {
    store.setState({
      ...getState(),
      focus: LOCAL_MACHINE,
      machines: {
        [LOCAL_MACHINE]: {
          key: LOCAL_MACHINE,
          name: "Mac",
          kind: "local",
          machineId: null,
          alwaysOn: null,
          color: "teal",
          colorSupported: true,
        },
      },
    });
  }

  it("takes the open thread's computer colour when turned on, on the desktop and the phone", () => {
    withColor();
    renderHeader([turn()]);
    expect(document.querySelector(".q-th-head")?.classList.contains("q-tinted")).toBe(false);
    cleanup();

    setTitlebarTint(true);
    withColor();
    renderHeader([turn()]);
    const head = document.querySelector<HTMLElement>(".q-th-head");
    expect(head?.classList.contains("q-tinted")).toBe(true);
    expect(head?.style.getPropertyValue("--mc")).not.toBe("");
    cleanup();

    stubPhoneLayout(true);
    withColor();
    renderHeader([turn()]);
    expect(document.querySelector(".q-ph-nav")?.classList.contains("q-tinted")).toBe(true);
  });

  it("stays plain for a computer with no colour", () => {
    setTitlebarTint(true);
    withColor();
    store.setState({
      ...getState(),
      machines: {
        [LOCAL_MACHINE]: { ...getState().machines[LOCAL_MACHINE], color: null } as never,
      },
    });
    renderHeader([turn()]);
    expect(document.querySelector(".q-th-head")?.classList.contains("q-tinted")).toBe(false);
  });
});

describe("ThreadHeader and what arrives late (ADR-299)", () => {
  afterEach(cleanup);

  it("keeps the pull request by the title, ahead of every button it must not move", () => {
    renderHeader([turn()]);
    const header = document.querySelector(".q-th-head") as HTMLElement;
    const lead = header.querySelector(".q-th-lead") as HTMLElement;
    // The title gives the room, so the lead holds it and nothing that is pressed by its place.
    expect(lead.firstElementChild?.classList.contains("q-th-titles")).toBe(true);
    for (const fixed of header.querySelectorAll(".q-th-state, .q-git-split, .q-th-actions")) {
      expect(lead.contains(fixed)).toBe(false);
      expect(lead.compareDocumentPosition(fixed) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    }
  });
});

describe("ThreadHeader while an approval waits (ADR-299)", () => {
  afterEach(cleanup);

  /** What stands in the header, in order: its buttons, and the state word. */
  function row(): string[] {
    const header = document.querySelector(".q-th-head") as HTMLElement;
    return [...header.querySelectorAll<HTMLElement>("button, .q-th-state")].map((node) =>
      node.classList.contains("q-th-state")
        ? "state"
        : // The sidebar's button also says how many threads wait; that is not its place.
          (node.getAttribute("aria-label")?.replace(/^(Show sidebar)\b.*/, "$1") ??
            (node.classList.contains("main") ? "git" : node.textContent)) ||
          "button",
    );
  }

  it("keeps every button and the state in place, and the git button idle", () => {
    renderHeader([turn({ status: "running" })], { ...summary, agent_state: "thinking" });
    const before = row();
    expect(before).toContain("git");
    expect(before).toContain("state");
    cleanup();

    renderHeader([turn({ status: "running" })], { ...summary, agent_state: "awaiting_approval" });
    expect(row()).toEqual(before);
    const git = document.querySelector(".q-git-part.main") as HTMLElement;
    expect(git.getAttribute("aria-disabled")).toBe("true");
    expect(
      (document.querySelector(".q-git-part.menu") as HTMLElement).matches(
        "[disabled], [data-disabled]",
      ),
    ).toBe(true);
    // The word says what the thread waits for.
    expect(document.querySelector(".q-th-state")?.textContent).toBe("Needs approval");
  });

  it("holds the room of every common state word, so they change in place", () => {
    renderHeader([turn({ status: "running" })], { ...summary, agent_state: "thinking" });
    const room = [...document.querySelectorAll<HTMLElement>(".q-th-state [data-text]")].map(
      (node) => node.dataset.text,
    );
    expect(room).toEqual(expect.arrayContaining(["Reading", "Running tool", "Needs approval"]));
  });
});

describe("ThreadHeader without Stop", () => {
  afterEach(() => {
    cleanup();
    vi.mocked(interruptThread).mockClear();
  });

  const running: ThreadSummary = {
    ...summary,
    agent_state: "thinking",
    active_turn_id: "turn_1",
  } as ThreadSummary;
  const online = { online: true } as HostSummary;

  function renderRunning(thread: ThreadSummary) {
    store.setState({
      ...getState(),
      threads: { thread_1: thread },
      logs: {
        thread_1: { ...createThreadLog(), loaded: true, turns: [turn({ status: "running" })] },
      },
    });
    render(<ThreadHeader summary={thread} host={online} onBack={() => {}} />);
  }

  it("has no Stop of its own: the composer's Send slot stops the turn (ADR-180)", () => {
    renderRunning(running);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    renderRunning({
      ...running,
      turn_controls: { stopping: true, queue_held: true, steer_ready: false },
    } as ThreadSummary);
    expect(screen.queryByRole("button", { name: "Stopping…" })).toBeNull();
    expect(interruptThread).not.toHaveBeenCalled();
  });
});
