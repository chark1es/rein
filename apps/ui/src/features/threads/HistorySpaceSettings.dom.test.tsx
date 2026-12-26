// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { JournalSpace } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  requests: [] as Array<[string, string]>,
  answer: (() => null) as (key: string, type: string) => unknown,
  older: [] as string[],
  targets: [] as Array<{ key: string; name: string }>,
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: string) => ({
    journalSpace: !mock.older.includes(key),
    request: async (body: { type: string }) => {
      mock.requests.push([key, body.type]);
      return { type: "journal_space", space: mock.answer(key, body.type) };
    },
  }),
}));
vi.mock("@/features/settingsScope/scope", () => ({
  useResolvedSettingsScope: () => ({ targets: mock.targets }),
}));

import { HistorySpaceSettings } from "./HistorySpaceSettings";

const GB = 1024 ** 3;
const full: JournalSpace = {
  file_bytes: 3 * GB,
  free_bytes: 2 * GB,
  worth_reclaiming: true,
  reclaiming: false,
};
const small: JournalSpace = { ...full, file_bytes: GB, free_bytes: 0, worth_reclaiming: false };

async function settle(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

describe("Settings → Threads → Storage", () => {
  beforeEach(async () => {
    await ensureNamespaces(["settings", "common"]);
    vi.useFakeTimers();
    mock.requests = [];
    mock.older = [];
    mock.targets = [{ key: "atlas", name: "atlas" }];
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("is not there while a computer has little to give back, or is too old to ask", async () => {
    mock.answer = () => small;
    mock.targets = [
      { key: "atlas", name: "atlas" },
      { key: "orion", name: "orion" },
    ];
    mock.older = ["orion"];
    const { container } = render(<HistorySpaceSettings />);
    await settle();
    expect(container.innerHTML).toBe("");
    expect(mock.requests).toEqual([["atlas", "get_journal_space"]]);
  });

  it("reclaims when asked, follows it to its end and says the new size", async () => {
    let space = full;
    mock.answer = (_key, type) => {
      if (type === "reclaim_journal_space") {
        space = { ...full, worth_reclaiming: false, reclaiming: true };
      }
      return space;
    };
    render(<HistorySpaceSettings />);
    await settle();
    expect(screen.getByRole("status").textContent).toContain("3 GB");
    expect(screen.getByRole("status").textContent).toContain("2 GB");
    expect(mock.requests).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "Reclaim space" }));
    await settle();
    const button = screen.getByRole("button", { name: "Reclaiming…" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
    await settle(2_000);
    expect(mock.requests.at(-1)).toEqual(["atlas", "get_journal_space"]);

    space = small;
    await settle(2_000);
    expect(screen.getByRole("status").textContent).toBe("Done. The history file now takes 1 GB.");
    expect(screen.queryByRole("button")).toBeNull();
    const asked = mock.requests.length;
    await settle(10_000);
    expect(mock.requests).toHaveLength(asked);
  });

  it("says why it was refused, and why a rebuild failed", async () => {
    mock.answer = (_key, type) => {
      if (type === "get_journal_space") return full;
      throw new ReinRequestError({
        code: "conflict",
        message: "An agent is working on this computer.",
        hint: "Wait until it is done, then try again",
      });
    };
    render(<HistorySpaceSettings />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Reclaim space" }));
    await settle();
    expect(screen.getByRole("alert").textContent).toBe(
      "An agent is working on this computer. Wait until it is done, then try again.",
    );
    cleanup();

    mock.answer = () => ({ ...full, failed: "database or disk is full" });
    render(<HistorySpaceSettings />);
    await settle();
    expect(screen.getByRole("alert").textContent).toContain("database or disk is full");
    expect(screen.getByRole("button", { name: "Reclaim space" })).toBeTruthy();
  });

  it("names each computer when Settings edits several", async () => {
    mock.answer = () => full;
    mock.targets = [
      { key: "atlas", name: "atlas" },
      { key: "orion", name: "orion" },
    ];
    render(<HistorySpaceSettings />);
    await settle();
    expect(screen.getByText("Thread history on atlas")).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Reclaim space" })[1] as HTMLElement);
    await settle();
    expect(mock.requests.at(-1)).toEqual(["orion", "reclaim_journal_space"]);
  });
});
