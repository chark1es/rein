// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const fake = vi.hoisted(() => ({
  threads: {} as Record<string, unknown>,
  supported: true,
  open: vi.fn(),
  restore: vi.fn(),
}));

vi.mock("@/hooks/use-inbox-input", () => ({
  useInboxInput: () => ({ threads: fake.threads }),
  useRowMachine: () => () => ({ name: "atlas" }),
}));
vi.mock("@/lib/store/appStore", () => ({
  openThread: (id: string) => fake.open(id),
  unarchiveThread: (id: string) => fake.restore(id),
  anyThreadArchive: () => fake.supported,
  useApp: (selector: (state: unknown) => unknown) => selector({}),
}));

import { ArchivedThreads } from "./ArchivedThreads";

await ensureNamespaces(["settings", "sidebar"]);

const thread = (id: string, title: string, archivedAt?: string) =>
  ({
    thread_id: id,
    title,
    workspace_path: "/work/api",
    settled_override: "settled",
    ...(archivedAt ? { archived_at: archivedAt } : {}),
  }) as ThreadSummary;

beforeEach(() => {
  fake.supported = true;
  fake.threads = {};
  fake.open.mockReset();
  fake.restore.mockReset().mockResolvedValue(true);
});
afterEach(cleanup);

describe("Settings → Threads → Archived threads", () => {
  it("lists archived threads newest first, opens one and restores one", async () => {
    fake.threads = {
      a: thread("a", "Older", "2026-01-01T00:00:00Z"),
      s: thread("s", "Only settled"),
      b: thread("b@@m", "Newer", "2026-01-02T00:00:00Z"),
    };
    render(<ArchivedThreads />);
    expect(screen.queryByText("Only settled")).toBeNull();
    const restore = screen.getAllByRole("button", { name: /^Restore/ });
    expect(restore.map((button) => button.getAttribute("aria-label"))).toEqual([
      "Restore “Newer”",
      "Restore “Older”",
    ]);
    expect(screen.getAllByText(/atlas · \/work\/api/)).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Older" }));
    expect(fake.open).toHaveBeenCalledWith("a");
    fireEvent.click(restore[0] as HTMLElement);
    expect(fake.restore).toHaveBeenCalledWith("b@@m");
    await waitFor(() => expect((restore[0] as HTMLButtonElement).disabled).toBe(false));
  });

  it("shows a long archive in pages", () => {
    for (let index = 0; index < 30; index += 1) {
      fake.threads[`t${index}`] = thread(`t${index}`, `Thread ${index}`, "2026-01-01T00:00:00Z");
    }
    render(<ArchivedThreads />);
    expect(screen.getAllByRole("button", { name: /^Restore/ })).toHaveLength(25);
    fireEvent.click(screen.getByRole("button", { name: "Show 5 more" }));
    expect(screen.getAllByRole("button", { name: /^Restore/ })).toHaveLength(30);
  });

  it("says how to archive when empty, and nothing when no computer has an archive", () => {
    const { rerender } = render(<ArchivedThreads />);
    expect(screen.getByText(/No archived threads/)).toBeTruthy();
    fake.supported = false;
    rerender(<ArchivedThreads key="older" />);
    expect(screen.queryByText("Archived threads")).toBeNull();
  });
});
