// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { GitThreadStatus } from "@/gen";
import "@/lib/i18n";
import { ensureNamespaces } from "@/lib/i18n";

const daemon = vi.hoisted(() => ({
  request: vi.fn(),
  toasts: [] as { variant?: string }[],
  state: { focus: null as string | null },
}));
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: daemon.request }),
  clientFor: (key: string) => ({
    request: (body: unknown) => daemon.request(body, key),
  }),
  getState: () => daemon.state,
  summaryOf: (id: string) => (id.startsWith("th") ? { title: "Fix the widget" } : undefined),
  useApp: (selector: (state: unknown) => unknown) => selector(daemon.state),
}));
vi.mock("@/lib/toast", () => ({
  pushToast: (toast: { variant?: string }) => daemon.toasts.push(toast),
}));
// The item's menu is not under test: only that it shows and what it does.
vi.mock("@/components/ui/menu", () => ({
  MenuItem: ({
    children,
    disabled,
    onSelect,
  }: {
    children: React.ReactNode;
    disabled?: boolean;
    onSelect: () => void;
  }) => (
    <button type="button" disabled={disabled} onClick={onSelect}>
      {children}
    </button>
  ),
}));

import { setKeptDataTarget } from "@/lib/store/refusals";
import { noteWorktreeStatus } from "./missingWorktree";
import { RunSetupDialog } from "./RunSetup";
import { RunSetupItem } from "./RunSetupItem";
import { useSetupAsked } from "./worktreeSetup";

await ensureNamespaces(["thread"]);

const status = (setup_held?: boolean) => ({ setup_held }) as unknown as GitThreadStatus;

/** The shell's one dialog, wherever the item was: a thread's pane or its row in the list. */
function Shell() {
  const asked = useSetupAsked();
  return asked ? <RunSetupDialog asked={asked} /> : null;
}

function show(threadId = "th") {
  return render(
    <>
      <RunSetupItem threadId={threadId} />
      <Shell />
    </>,
  );
}

const item = () => screen.queryByRole("button", { name: "Run setup…" });

afterEach(() => {
  cleanup();
  act(() => noteWorktreeStatus("th", status()));
  daemon.request.mockReset();
  daemon.toasts = [];
  daemon.state = { focus: null };
});

describe("Run setup", () => {
  it("is offered only while a fork's setup is held back", () => {
    show();
    expect(item()).toBeNull();
    act(() => noteWorktreeStatus("other", status(true)));
    expect(item()).toBeNull();
    act(() => noteWorktreeStatus("th", status(true)));
    expect(item()).toBeTruthy();
  });

  it("asks first, and a cancel runs nothing", async () => {
    noteWorktreeStatus("th", status(true));
    show();
    fireEvent.click(item() as HTMLElement);
    expect(await screen.findByText(/somebody else’s fork/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText(/somebody else’s fork/)).toBeNull());
    expect(daemon.request).not.toHaveBeenCalled();
    expect(item()).toBeTruthy();
  });

  it("runs it once confirmed, and is gone when it is done", async () => {
    noteWorktreeStatus("th", status(true));
    daemon.request.mockResolvedValue({ type: "git_status", status: status() });
    show();
    fireEvent.click(item() as HTMLElement);
    fireEvent.click(await screen.findByRole("button", { name: "Run setup" }));
    await waitFor(() => expect(daemon.toasts).toHaveLength(1));
    expect(daemon.request.mock.calls[0]?.[0]).toEqual({
      type: "set_up_worktree",
      thread_id: "th",
    });
    expect(daemon.toasts[0]?.variant).toBe("success");
    expect(item()).toBeNull();
  });

  it("names the thread, since a row can ask while another one is open", async () => {
    noteWorktreeStatus("th", status(true));
    show();
    fireEvent.click(item() as HTMLElement);
    expect(await screen.findByText(/^Thread: Fix the widget\./)).toBeTruthy();
  });

  it("runs on the computer it was asked about, whichever is in front when it is confirmed", async () => {
    noteWorktreeStatus("th", status(true));
    daemon.request.mockResolvedValue({ type: "git_status", status: status() });
    daemon.state = { focus: "studio" };
    show();
    fireEvent.click(item() as HTMLElement);
    const confirm = await screen.findByRole("button", { name: "Run setup" });
    daemon.state = { focus: "laptop" };
    fireEvent.click(confirm);
    await waitFor(() => expect(daemon.request).toHaveBeenCalled());
    expect(daemon.request.mock.calls[0]?.[1]).toBe("studio");
  });

  describe("from the row of a thread on another computer than the one in front", () => {
    const row = "th@@studio";
    afterEach(() => {
      setKeptDataTarget((key) => key);
      act(() => noteWorktreeStatus(row, status()));
    });

    it("goes to that computer, by the thread's own id there", async () => {
      noteWorktreeStatus(row, status(true));
      daemon.request.mockResolvedValue({ type: "git_status", status: status() });
      daemon.state = { focus: "laptop" };
      show(row);
      fireEvent.click(item() as HTMLElement);
      fireEvent.click(await screen.findByRole("button", { name: "Run setup" }));
      await waitFor(() => expect(daemon.toasts).toHaveLength(1));
      expect(daemon.request.mock.calls).toEqual([
        [{ type: "set_up_worktree", thread_id: "th" }, "studio"],
      ]);
      // What was held there is not any more.
      expect(item()).toBeNull();
    });

    it("runs nowhere once another computer has its place", async () => {
      noteWorktreeStatus(row, status(true));
      daemon.state = { focus: "laptop" };
      show(row);
      fireEvent.click(item() as HTMLElement);
      const confirm = await screen.findByRole("button", { name: "Run setup" });
      setKeptDataTarget((key) => (key === "studio" ? "studio paired anew" : key));
      fireEvent.click(confirm);
      await waitFor(() => expect(daemon.toasts[0]?.variant).toBe("error"));
      expect(daemon.request).not.toHaveBeenCalled();
    });
  });

  it("stays offered when it fails, with the reason", async () => {
    noteWorktreeStatus("th", status(true));
    daemon.request.mockRejectedValue(new Error("the submodule could not be cloned"));
    show();
    fireEvent.click(item() as HTMLElement);
    fireEvent.click(await screen.findByRole("button", { name: "Run setup" }));
    await waitFor(() => expect(daemon.toasts).toHaveLength(1));
    expect(daemon.toasts[0]?.variant).toBe("error");
    await waitFor(() => expect(item()).toBeTruthy());
  });
});
