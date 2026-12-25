// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { GitThreadStatus } from "@/gen";
import "@/lib/i18n";

const daemon = vi.hoisted(() => ({ request: vi.fn(), toasts: [] as { variant?: string }[] }));
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: daemon.request }),
  getState: () => ({ focus: null }),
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

import { noteWorktreeStatus } from "./missingWorktree";
import { RunSetupDialog, RunSetupItem } from "./RunSetup";

const status = (setup_held?: boolean) => ({ setup_held }) as unknown as GitThreadStatus;

function show() {
  return render(
    <>
      <RunSetupItem threadId="th" />
      <RunSetupDialog threadId="th" />
    </>,
  );
}

const item = () => screen.queryByRole("button", { name: "Run setup…" });

afterEach(() => {
  cleanup();
  act(() => noteWorktreeStatus("th", status()));
  daemon.request.mockReset();
  daemon.toasts = [];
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
