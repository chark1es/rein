// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ProjectActionRun, TerminalInfo, TerminalShell } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

type ViewProps = {
  attachTo?: string | null;
  name?: string;
  onTerminal?: (terminalId: string) => void;
  onFind?: () => void;
  onFindResults?: (results: { index: number; total: number } | null) => void;
  onController?: (controller: unknown) => void;
  shell?: { path: string; args: string[] } | null;
  onShell?: (shell: string) => void;
  onPhase?: (phase: string) => void;
  onTitle?: (title: string) => void;
};

const fakes = vi.hoisted(() => ({
  views: [] as ViewProps[],
  /** Sessions opened (fake views mounted). */
  mounts: 0,
  /** What the fake daemon says it spawned for a tab with no chosen shell. */
  spawned: "C:\\WINDOWS\\system32\\cmd.exe",
  shells: null as TerminalShell[] | null,
  requests: [] as Array<{ type: string }>,
  /** When set, a session fails to open instead of reporting a shell. */
  failOpen: false,
  /** When set, a session stays opening and reports nothing. */
  silent: false,
  deferController: false,
  notices: [] as string[],
  /** Options each `terminal_shells` request was sent with. */
  shellsOptions: [] as Array<{ timeoutMs?: number } | undefined>,
  /** When set, `terminal_shells` answers come from here instead. */
  shellsAnswer: null as (() => Promise<TerminalShell[]>) | null,
  /** Renders the phone layout. */
  phone: false,
  /** What `terminal_list` answers with; null refuses it. */
  terminals: [] as TerminalInfo[] | null,
  runs: [] as ProjectActionRun[],
  status: "online",
  onStatus: null as null | (() => void),
  /** Controller calls of the mounted views, by the terminal they show. */
  calls: [] as Array<[string, string]>,
}));

vi.mock("@/hooks/use-media-query", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/hooks/use-media-query")>();
  return { ...actual, useIsPhone: () => fakes.phone };
});

vi.mock("@/lib/toast", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/toast")>()),
  pushToast: (toast: { title: string }) => fakes.notices.push(toast.title),
}));

vi.mock("./TerminalView", () => ({
  TerminalOpening: () => <p>Opening shell…</p>,
  TerminalOffline: () => <p>The daemon is offline.</p>,
  TerminalView: (props: ViewProps) => {
    fakes.views.push(props);
    // Like the real view: the session opens once per mount, whatever the
    // callbacks' identities do afterwards.
    // biome-ignore lint/correctness/useExhaustiveDependencies: runs once per mount like a session open
    useEffect(() => {
      fakes.mounts += 1;
      if (fakes.deferController) return;
      const terminal = props.attachTo ?? `term_new_${fakes.mounts}`;
      const call = (name: string) => (text?: unknown) =>
        void fakes.calls.push([name, typeof text === "string" ? text : terminal]);
      props.onController?.({
        close: call("close"),
        endFind: call("endFind"),
        focus: call("focus"),
        findNext: call("findNext"),
      });
      if (fakes.silent) return;
      props.onTerminal?.(terminal);
      if (fakes.failOpen) {
        props.onPhase?.("error");
        return;
      }
      // An attached terminal reports the shell its tab already has.
      if (!props.attachTo) props.onShell?.(props.shell?.path ?? fakes.spawned);
      props.onTitle?.("Administrator: C:\\WINDOWS\\system32\\cmd.exe");
    }, []);
    // Stands in for xterm's input, which keeps Tab for the shell, and for
    // the output's own controls (Retry).
    return (
      <>
        <div className="terminal-surface">
          <textarea aria-label="Terminal input" />
        </div>
        <button type="button">Try again</button>
      </>
    );
  },
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = {
    getSnapshot: () => ({ status: fakes.status }),
    onStatus: (listener: () => void) => {
      fakes.onStatus = listener;
      return () => undefined;
    },
    reconnectNow: () => undefined,
    request: async (body: { type: string }, options?: { timeoutMs?: number }) => {
      fakes.requests.push(body);
      if (body.type === "terminal_list") {
        if (!fakes.terminals) throw new Error("refused");
        return { type: "terminals", terminals: fakes.terminals };
      }
      if (body.type === "list_project_action_runs") {
        return { type: "project_action_runs", runs: fakes.runs };
      }
      if (body.type === "terminal_shells") {
        fakes.shellsOptions.push(options);
        if (fakes.shellsAnswer) {
          return { type: "terminal_shells", shells: await fakes.shellsAnswer() };
        }
        if (!fakes.shells) throw new Error("unknown request");
        return { type: "terminal_shells", shells: fakes.shells };
      }
      return { type: "ack" };
    },
  };
  return { ...actual, getClient: () => client };
});

import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { resetTerminalAttachesForTests, showTerminal } from "./attachQueue";
import { TerminalPanel } from "./TerminalPanel";

await ensureNamespaces(["thread"]);

/** The app's global shortcut handler, as the shell mounts it. */
function Shortcuts() {
  useKeyboardShortcuts();
  return null;
}

const shell = (name: string, path: string, args: string[] = [], isDefault = false) => ({
  id: name.toLowerCase().replace(/[^a-z0-9]+/g, "-"),
  name,
  path,
  args,
  default: isDefault,
});

const WINDOWS_SHELLS: TerminalShell[] = [
  shell("cmd", "C:\\WINDOWS\\system32\\cmd.exe", [], true),
  shell("PowerShell 7", "C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
  shell("Ubuntu (WSL)", "C:\\WINDOWS\\System32\\wsl.exe", ["-d", "Ubuntu"]),
];

function renderPanel() {
  return render(
    <TerminalPanel
      threadId="thread_1"
      host="host_1"
      cwd={"C:\\Users\\ada\\code"}
      onClose={() => {}}
    />,
  );
}

beforeAll(installPopupStubs);

beforeEach(() => {
  fakes.views.length = 0;
  fakes.requests.length = 0;
  fakes.shells = WINDOWS_SHELLS;
  fakes.failOpen = false;
  fakes.silent = false;
  fakes.deferController = false;
  fakes.notices.length = 0;
  fakes.shellsOptions.length = 0;
  fakes.shellsAnswer = null;
  fakes.phone = false;
  fakes.terminals = [];
  fakes.runs = [];
  fakes.status = "online";
  fakes.calls.length = 0;
});

async function menuItems(): Promise<Array<string | null>> {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Choose a shell" }));
  });
  const items = await screen.findAllByRole("menuitem");
  return items.map((item) => item.textContent);
}

async function closeMenu() {
  await act(async () => {
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  });
  await waitFor(() => expect(screen.queryAllByRole("menuitem")).toHaveLength(0));
}

afterEach(() => {
  cleanup();
  resetTerminalAttachesForTests();
});

function running(id: string, shellPath: string, alive = true): TerminalInfo {
  return {
    terminal_id: id,
    stream_id: 1,
    thread_id: "thread_1",
    host: "host_1",
    cwd: "/src",
    shell: shellPath,
    cols: 80,
    rows: 24,
    alive,
    viewers: 0,
    exit: null,
  };
}

describe("a thread's running terminals", () => {
  const views = () => fakes.views.map((view) => view.attachTo);

  it("come back as tabs, and only the one shown is viewed", async () => {
    fakes.shells = [
      shell("zsh", "/bin/zsh", [], true),
      shell("fish", "/usr/bin/fish"),
      shell("bash", "/bin/bash"),
    ];
    fakes.terminals = [
      running("term_1", "/usr/bin/fish"),
      running("term_2", "/bin/bash"),
      running("term_3", "/bin/sh", false),
    ];
    fakes.runs = [{ terminal_id: "term_2", action: "Dev" } as ProjectActionRun];
    renderPanel();
    // The running ones only: the picked shell's name, and the action's.
    const dev = await screen.findByRole("tab", { name: "Dev" });
    const tabs = screen.getAllByRole("tab");
    expect(tabs.map((tab) => tab.textContent)).toEqual(["fish", "Dev"]);
    expect(dev.getAttribute("aria-selected")).toBe("true");
    // No shell is opened, and the tab behind sizes nothing.
    expect(new Set(views())).toEqual(new Set(["term_2"]));

    fireEvent.click(tabs[0] as HTMLElement);
    expect(new Set(views())).toEqual(new Set(["term_1", "term_2"]));
  });

  it("show the terminal that was in front when the person comes back", async () => {
    fakes.terminals = [running("term_1", "/bin/zsh"), running("term_2", "/bin/zsh")];
    const first = renderPanel();
    fireEvent.click((await screen.findAllByRole("tab"))[0] as HTMLElement);
    first.unmount();
    // Leaving the thread closes nothing.
    expect(fakes.calls.filter(([name]) => name === "close")).toEqual([]);
    expect(fakes.requests.some((request) => request.type === "terminal_close")).toBe(false);

    fakes.views.length = 0;
    renderPanel();
    await screen.findAllByRole("tab");
    expect(new Set(views())).toEqual(new Set(["term_1"]));
  });

  it("end only with the tab's X, also for one that was never shown", async () => {
    fakes.shells = null;
    fakes.terminals = [running("term_7", "/bin/zsh"), running("term_8", "/bin/bash")];
    renderPanel();
    fireEvent.click(await screen.findByRole("button", { name: "Close zsh" }));
    await screen.findByRole("alertdialog", { name: "End zsh?" });
    expect(screen.getByText(/on every device/)).toBeTruthy();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Cancel" })),
    );
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(fakes.requests.some((request) => request.type === "terminal_close")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Close zsh" }));
    fireEvent.click(await screen.findByRole("button", { name: "End terminal" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(fakes.requests.filter((request) => request.type === "terminal_close")).toEqual([
      { type: "terminal_close", terminal_id: "term_7" },
    ]);
    fireEvent.click(screen.getByRole("button", { name: "Close bash" }));
    fireEvent.click(await screen.findByRole("button", { name: "End terminal" }));
    expect(fakes.calls.filter(([name]) => name === "close")).toEqual([["close", "term_8"]]);
  });

  it("keeps the original target when another terminal opens during confirmation", async () => {
    fakes.terminals = [running("term_8", "/bin/bash")];
    renderPanel();
    fireEvent.click(await screen.findByRole("button", { name: "Close bash" }));
    await screen.findByRole("alertdialog");
    act(() => showTerminal({ threadId: "thread_1", terminalId: "term_9", label: "Build" }));
    fireEvent.click(screen.getByRole("button", { name: "End terminal" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(fakes.calls.filter(([name]) => name === "close")).toEqual([["close", "term_8"]]);
    expect(screen.getByRole("tab", { name: "Build" }).getAttribute("aria-selected")).toBe("true");
  });

  it.each(["opening", "running", "exited", "replaced"])(
    "accepts a close asked before controller registration when the shell is %s",
    async (phase) => {
      fakes.deferController = true;
      renderPanel();
      fireEvent.click(await screen.findByRole("button", { name: /^Close cmd/ }));
      await screen.findByRole("alertdialog");
      const view = fakes.views.at(-1);
      const close = vi.fn();
      act(() => {
        view?.onController?.({ close });
        if (phase !== "opening") view?.onTerminal?.("term_first");
        if (phase === "exited") view?.onPhase?.("exited");
        if (phase === "replaced") view?.onTerminal?.("term_second");
      });
      fireEvent.click(screen.getByRole("button", { name: "End terminal" }));
      await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
      expect(close).toHaveBeenCalledTimes(phase === "opening" || phase === "running" ? 1 : 0);
      expect(screen.queryAllByRole("tab")).toHaveLength(phase === "replaced" ? 1 : 0);
      expect(fakes.notices).toEqual(
        phase === "replaced" ? ["The terminal changed. Nothing was closed."] : [],
      );
    },
  );

  it("dismisses an exited shell immediately and rechecks a pending close", async () => {
    renderPanel();
    fireEvent.click(await screen.findByRole("button", { name: /^Close cmd/ }));
    await screen.findByRole("alertdialog");
    act(() => fakes.views.at(-1)?.onPhase?.("exited"));
    fireEvent.click(screen.getByRole("button", { name: "End terminal" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(fakes.calls.filter(([name]) => name === "close")).toEqual([]);
    expect(screen.queryByRole("tab")).toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: "New terminal" })[0] as HTMLElement);
    await screen.findByRole("tab", { name: /cmd/ });
    act(() => fakes.views.at(-1)?.onPhase?.("exited"));
    fireEvent.click(screen.getByRole("button", { name: /^Close cmd/ }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByRole("tab")).toBeNull();
  });

  it("join an action's terminal asked for before the panel opened, once", async () => {
    showTerminal({ threadId: "thread_1", terminalId: "term_2", label: "Dev" });
    fakes.terminals = [running("term_1", "/bin/zsh"), running("term_2", "/bin/sh")];
    renderPanel();
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(2));
    const dev = screen.getByRole("tab", { name: "Dev" });
    expect(dev.getAttribute("aria-selected")).toBe("true");
    expect(new Set(views())).toEqual(new Set(["term_2"]));
  });

  it("are asked for again after a connection that was down, before any shell opens", async () => {
    fakes.status = "offline";
    fakes.terminals = [running("term_1", "/bin/zsh")];
    renderPanel();
    await act(async () => {});
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(fakes.requests.some((request) => request.type === "terminal_list")).toBe(false);
    fakes.status = "online";
    await act(async () => fakes.onStatus?.());
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(new Set(views())).toEqual(new Set(["term_1"]));
  });

  it("give way to a new shell when the daemon refuses to list them", async () => {
    fakes.terminals = null;
    renderPanel();
    await screen.findByRole("tab", { name: /cmd/ });
    expect(fakes.views.at(-1)?.attachTo).toBeNull();
  });
});

describe("find in the terminal", () => {
  it("opens from the terminal's chord, counts as you type and gives focus back", async () => {
    renderPanel();
    await screen.findByRole("tab", { name: /cmd/ });
    act(() => fakes.views.at(-1)?.onFind?.());
    const field = screen.getByRole("textbox", { name: "Find in terminal" });
    expect(document.activeElement).toBe(field);
    fireEvent.change(field, { target: { value: "err" } });
    expect(fakes.calls).toContainEqual(["findNext", "err"]);
    act(() => fakes.views.at(-1)?.onFindResults?.({ index: 1, total: 7 }));
    expect(screen.getByRole("status").textContent).toBe("2 of 7");
    act(() => fakes.views.at(-1)?.onFindResults?.({ index: -1, total: 0 }));
    expect(screen.getByRole("status").textContent).toBe("No matches");

    fakes.calls.length = 0;
    fireEvent.keyDown(field, { key: "Escape" });
    expect(screen.queryByRole("textbox", { name: "Find in terminal" })).toBeNull();
    expect(fakes.calls.map(([name]) => name)).toEqual(["endFind", "focus"]);
  });
});

describe("TerminalPanel", () => {
  it("labels a tab with the shell's short name, not its path or title", async () => {
    renderPanel();
    const tab = await screen.findByRole("tab", { name: /cmd/ });
    expect(tab.textContent).not.toContain("\\");
    // The program's own title is only a tooltip.
    await waitFor(() => expect(tab.getAttribute("aria-description")).toContain("Administrator"));
    expect(screen.getByText("~\\code", { exact: false })).toBeTruthy();
  });

  it("lists terminals in a vertical column beside the output", async () => {
    renderPanel();
    await screen.findByRole("tab", { name: /cmd/ });
    fireEvent.click(screen.getByRole("button", { name: "New terminal" }));

    const list = screen.getByRole("tablist", { name: "Terminals" });
    expect(list.getAttribute("aria-orientation")).toBe("vertical");
    // The new-terminal control heads the column; the header keeps only
    // find, the cwd and size, the health dot and close-panel.
    const column = list.closest(".q-term-side");
    expect(column).toBeTruthy();
    expect(column?.contains(screen.getByRole("button", { name: "New terminal" }))).toBe(true);
    expect(column?.contains(screen.getByRole("button", { name: "Choose a shell" }))).toBe(true);
    const head = document.querySelector(".q-term-head");
    expect(head?.querySelector('[role="tab"]')).toBeNull();
    expect(head?.contains(screen.getByRole("button", { name: "Close terminal panel" }))).toBe(true);

    // Each row closes its own terminal.
    expect(screen.getAllByRole("button", { name: /^Close cmd/ })).toHaveLength(2);

    // Arrow keys move along the column.
    const tabs = screen.getAllByRole("tab");
    expect(tabs[1]?.getAttribute("aria-selected")).toBe("true");
    tabs[1]?.focus();
    fireEvent.keyDown(tabs[1] as HTMLElement, { key: "ArrowUp" });
    await waitFor(() => expect(tabs[0]?.getAttribute("aria-selected")).toBe("true"));
  });

  it("opens the default from + and a chosen shell from the menu", async () => {
    renderPanel();
    await waitFor(() =>
      expect(fakes.requests).toContainEqual({ type: "terminal_shells", host: "host_1" }),
    );

    fireEvent.click(screen.getByRole("button", { name: "New terminal" }));
    expect(fakes.views.at(-1)?.shell ?? null).toBeNull();
    expect(screen.getAllByRole("tab")).toHaveLength(2);

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Choose a shell" }));
    });
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual([
      "cmdDefault",
      "PowerShell 7",
      "Ubuntu (WSL)",
    ]);
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Ubuntu (WSL)" }));
    });
    expect(fakes.views.at(-1)?.shell).toEqual({
      path: "C:\\WINDOWS\\System32\\wsl.exe",
      args: ["-d", "Ubuntu"],
    });
    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(3);
    expect(tabs[2]?.textContent).toContain("Ubuntu (WSL)");
  });

  it("offers only the default when the daemon cannot list shells", async () => {
    fakes.shells = null;
    fakes.spawned = "/usr/local/bin/fish";
    renderPanel();
    expect(await screen.findByRole("tab", { name: /fish/ })).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Choose a shell" }));
    });
    const items = await screen.findAllByRole("menuitem");
    // No "Default" hint beside a generic "Default shell".
    expect(items.map((item) => item.textContent)).toEqual(["Default shell"]);
    fireEvent.click(items[0] as HTMLElement);
    expect(fakes.views.at(-1)?.shell ?? null).toBeNull();
    fakes.spawned = "C:\\WINDOWS\\system32\\cmd.exe";
  });
  it("asks for the list again each time the menu opens, one request at a time", async () => {
    renderPanel();
    expect(await menuItems()).toEqual(["cmdDefault", "PowerShell 7", "Ubuntu (WSL)"]);
    await closeMenu();
    const asked = () => fakes.requests.filter((request) => request.type === "terminal_shells");
    const before = asked().length;
    // An older daemon never answers this request, so it gets a short timeout.
    expect(fakes.shellsOptions[0]).toEqual({ timeoutMs: 5_000 });

    // A slow answer: the menu keeps showing the list it has.
    let release: (shells: TerminalShell[]) => void = () => {};
    fakes.shellsAnswer = () =>
      new Promise((resolve) => {
        release = resolve;
      });
    expect(await menuItems()).toEqual(["cmdDefault", "PowerShell 7", "Ubuntu (WSL)"]);
    expect(asked()).toHaveLength(before + 1);
    await closeMenu();

    // Opening again (twice) while it is pending sends nothing new yet.
    await menuItems();
    await closeMenu();
    await menuItems();
    expect(asked()).toHaveLength(before + 1);

    // Its answer, with a newly installed shell, replaces the list, and the
    // refreshes asked for meanwhile become exactly one more request.
    const installed = [...WINDOWS_SHELLS, shell("Git Bash", "D:\\Git\\bin\\bash.exe")];
    await act(async () => {
      release(installed);
    });
    await waitFor(() =>
      expect(screen.getAllByRole("menuitem").map((item) => item.textContent)).toContain("Git Bash"),
    );
    expect(asked()).toHaveLength(before + 2);
    await act(async () => {
      release(installed);
    });
    expect(asked()).toHaveLength(before + 2);
    await closeMenu();

    // Once that has answered, the next open asks again.
    fakes.shellsAnswer = null;
    await menuItems();
    expect(asked()).toHaveLength(before + 3);
  });

  it("scrolls a new terminal's row into view without taking focus", async () => {
    const scrolled: Array<{ row: Element; options: unknown }> = [];
    const original = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function (this: Element, options?: unknown) {
      scrolled.push({ row: this, options });
    } as typeof Element.prototype.scrollIntoView;
    try {
      renderPanel();
      await screen.findByRole("tab", { name: /cmd/ });
      const plus = screen.getByRole("button", { name: "New terminal" });
      plus.focus();
      scrolled.length = 0;
      fireEvent.click(plus);

      const tabs = screen.getAllByRole("tab");
      const row = tabs[1]?.closest(".q-ttab-row");
      await waitFor(() => expect(scrolled.at(-1)?.row).toBe(row));
      expect(scrolled.at(-1)?.options).toEqual({ block: "nearest", inline: "nearest" });
      expect(document.activeElement).toBe(plus);
    } finally {
      Element.prototype.scrollIntoView = original;
    }
  });

  it("gives a tab that is still opening a readable tooltip", async () => {
    fakes.shells = null;
    fakes.silent = true;
    renderPanel();
    const tab = await screen.findByRole("tab");
    expect(tab.getAttribute("aria-description")).toMatch(/^Terminal/);
  });

  it("asks before ending an opening shell and keeps the panel close immediate", async () => {
    fakes.silent = true;
    fakes.shells = null;
    const hide = vi.fn();
    render(<TerminalPanel threadId="thread_1" host="host_1" cwd="/src" onClose={hide} />);
    await screen.findByRole("tab");
    fireEvent.click(screen.getByRole("button", { name: "Close terminal panel" }));
    expect(hide).toHaveBeenCalledOnce();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Close Terminal" }));
    await screen.findByRole("alertdialog", { name: "End Terminal?" });
    expect(fakes.calls.filter(([name]) => name === "close")).toEqual([]);
    act(() => fakes.views.at(-1)?.onTerminal?.("term_opening"));
    fireEvent.click(screen.getByRole("button", { name: "End terminal" }));
    expect(fakes.calls.filter(([name]) => name === "close")).toHaveLength(1);
  });

  it("marks a closed shell on its named tab and clears the live indicator", async () => {
    renderPanel();
    const tab = await screen.findByRole("tab", { name: /cmd/ });
    act(() => fakes.views.at(-1)?.onPhase?.("closed"));
    expect(tab.querySelector(".q-danger")).toBeTruthy();
    expect(tab.getAttribute("aria-description")).toBe("This terminal closed while you were away.");
    expect(document.querySelector(".q-term-head .q-health")).toBeNull();
  });

  it("names a tab that failed to open instead of leaving it as …", async () => {
    fakes.shells = null;
    fakes.failOpen = true;
    renderPanel();
    const tab = await screen.findByRole("tab", { name: /Terminal/ });
    expect(tab.textContent).not.toContain("…");

    // A picked shell that fails keeps its own name.
    fakes.shells = WINDOWS_SHELLS;
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Choose a shell" }));
    });
    await act(async () => {
      fireEvent.click(await screen.findByRole("menuitem", { name: "Ubuntu (WSL)" }));
    });
    const tabs = screen.getAllByRole("tab");
    expect(tabs.at(-1)?.textContent).toContain("Ubuntu (WSL)");
  });
  it("on a phone, + opens the default and asks again until there is a choice", async () => {
    fakes.phone = true;
    fakes.shells = [shell("zsh", "/bin/zsh", [], true)];
    renderPanel();
    const asked = () => fakes.requests.filter((request) => request.type === "terminal_shells");
    await waitFor(() => expect(asked()).toHaveLength(1));

    // Only the default: + opens it directly, and asks for the list again.
    let release: (shells: TerminalShell[]) => void = () => {};
    fakes.shellsAnswer = () =>
      new Promise((resolve) => {
        release = resolve;
      });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "New terminal" }));
    });
    expect(fakes.views.at(-1)?.shell ?? null).toBeNull();
    expect(asked()).toHaveLength(2);
    expect(fakes.shellsOptions.at(-1)).toEqual({ timeoutMs: 5_000 });

    // A press while that request is pending opens a tab but sends no request.
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "New terminal" }));
    });
    expect(asked()).toHaveLength(2);
    const both = [shell("zsh", "/bin/zsh", [], true), shell("fish", "/usr/bin/fish")];
    await act(async () => {
      release(both);
    });
    // The press made while it was pending is answered by one more request.
    expect(asked()).toHaveLength(3);
    await act(async () => {
      release(both);
    });

    // Now there is a choice: the same control opens the shell menu.
    const chooser = await screen.findByRole("button", { name: "Choose a shell" });
    expect(screen.queryByRole("button", { name: "New terminal" })).toBeNull();
    await act(async () => {
      fireEvent.click(chooser);
    });
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["zshDefault", "fish"]);
  });
  it("puts the terminal list before the output in focus order", async () => {
    renderPanel();
    await screen.findByRole("tab", { name: /cmd/ });
    const surface = document.querySelector(".q-term-out") as HTMLElement;
    const closePanel = screen.getByRole("button", { name: "Close terminal panel" });
    const column = [
      screen.getByRole("button", { name: "New terminal" }),
      screen.getByRole("button", { name: "Choose a shell" }),
      screen.getByRole("tablist", { name: "Terminals" }),
    ];
    const follows = (a: Node, b: Node) =>
      (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
    // Header, then the column, then the output (where xterm keeps Tab).
    for (const control of column) {
      expect(follows(closePanel, control)).toBe(true);
      expect(follows(control, surface)).toBe(true);
    }
  });

  it("shows the active row when the list appears", async () => {
    const scrolled: Element[] = [];
    const original = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function (this: Element) {
      scrolled.push(this);
    } as typeof Element.prototype.scrollIntoView;
    try {
      fakes.phone = true;
      const view = renderPanel();
      await waitFor(() => expect(fakes.views.length).toBeGreaterThan(0));
      expect(scrolled).toHaveLength(0);
      const mounts = fakes.mounts;

      // Phone to desktop: same active terminal, but its row is new.
      fakes.phone = false;
      view.rerender(
        <TerminalPanel
          threadId="thread_1"
          host="host_1"
          cwd={"C:\\Users\\ada\\code"}
          onClose={() => {}}
        />,
      );
      const row = screen.getAllByRole("tab")[0]?.closest(".q-ttab-row");
      await waitFor(() => expect(scrolled.at(-1)).toBe(row));
      // The layout change did not reopen the session.
      expect(fakes.mounts).toBe(mounts);
    } finally {
      Element.prototype.scrollIntoView = original;
    }
  });
  it("starts nothing while hidden, and a shell once it is shown", async () => {
    const panel = (hidden: boolean) => (
      <TerminalPanel
        threadId="thread_1"
        host="host_1"
        cwd={"C:\\Users\\ada\\code"}
        hidden={hidden}
        onClose={() => {}}
      />
    );
    const mounts = fakes.mounts;
    const view = render(panel(true));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(fakes.requests.some((request) => request.type === "terminal_list")).toBe(false);
    expect(fakes.mounts).toBe(mounts);
    view.rerender(panel(false));
    await screen.findByRole("tab", { name: /cmd/ });
    expect(fakes.mounts).toBe(mounts + 1);
  });

  it("moves focus from the terminal to its row with the focus-controls chord", async () => {
    render(
      <>
        <Shortcuts />
        <TerminalPanel
          threadId="thread_1"
          host="host_1"
          cwd={"C:\\Users\\ada\\code"}
          onClose={() => {}}
        />
      </>,
    );
    await screen.findByRole("tab", { name: /cmd/ });
    fireEvent.click(screen.getByRole("button", { name: "New terminal" }));
    const tabs = screen.getAllByRole("tab");
    expect(tabs[1]?.getAttribute("aria-selected")).toBe("true");

    // The header says how to leave the terminal only while it has focus.
    const hint = () => document.querySelector(".q-term-head .q-term-hint")?.textContent ?? null;
    expect(hint()).toBeNull();
    // The list says how to get back to it.
    const list = screen.getByRole("tablist", { name: "Terminals" });
    expect(list.getAttribute("aria-keyshortcuts")).toMatch(/^(Control|Meta)\+Shift\+F6$/);
    expect(list.getAttribute("aria-description")).toMatch(/F6 moves focus here from the terminal$/);

    // Focus in the active terminal's input: Tab is not the app's.
    // Only the active terminal's view is shown.
    const input = screen.getByRole("textbox", { name: "Terminal input" });
    // Not for the output's Retry button, only for xterm itself.
    act(() => screen.getByRole("button", { name: "Try again" }).focus());
    expect(hint()).toBeNull();
    act(() => input.focus());
    expect(hint()).toBe("Ctrl+Shift+F6 to reach terminal controls");
    act(() => screen.getByRole("button", { name: "Try again" }).focus());
    expect(hint()).toBeNull();
    act(() => input.focus());
    const tab = fireEvent.keyDown(input, { key: "Tab", code: "Tab" });
    expect(tab).toBe(true);
    expect(document.activeElement).toBe(input);

    // Not while a modal dialog is open.
    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-modal", "true");
    document.body.append(dialog);
    fireEvent.keyDown(input, { key: "F6", code: "F6", ctrlKey: true, shiftKey: true });
    expect(document.activeElement).toBe(input);
    dialog.remove();

    // The chord lands on the active terminal's row, and the hint goes.
    act(() => {
      fireEvent.keyDown(input, { key: "F6", code: "F6", ctrlKey: true, shiftKey: true });
    });
    expect(document.activeElement).toBe(tabs[1]);
    expect(hint()).toBeNull();
  });

  it("moves focus to + when no terminal is open", async () => {
    render(
      <>
        <Shortcuts />
        <TerminalPanel
          threadId="thread_1"
          host="host_1"
          cwd={"C:\\Users\\ada\\code"}
          onClose={() => {}}
        />
      </>,
    );
    await screen.findByRole("tab", { name: /cmd/ });
    fireEvent.click(screen.getByRole("button", { name: /^Close cmd/ }));
    fireEvent.click(await screen.findByRole("button", { name: "End terminal" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    fireEvent.keyDown(document.body, { key: "F6", code: "F6", ctrlKey: true, shiftKey: true });
    // The column's "+", not the empty state's button.
    expect(document.activeElement).toBe(document.querySelector(".q-term-side [data-term-new]"));
    expect(document.activeElement?.getAttribute("aria-label")).toBe("New terminal");
  });
});
