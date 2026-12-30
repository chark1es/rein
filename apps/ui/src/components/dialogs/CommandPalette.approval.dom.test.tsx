// @vitest-environment jsdom
/** What the palette may answer (ADR-322): the request its person had on screen. */
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const answerApproval = vi.hoisted(() => vi.fn(async () => true));
vi.mock("@/lib/answerApproval", async (original) => ({
  ...(await original<typeof import("@/lib/answerApproval")>()),
  answerApproval,
}));
// The answer fields load lazily in the app; here they are there at once.
vi.mock("@/components/thread/lazyAnswers", async () => ({
  ...(await import("@/components/thread/ApprovalAnswer")),
}));

import { DIALOG_NAMESPACES } from "@/components/shell/lazyDialogs";
import { ApprovalCard } from "@/components/thread/ApprovalCard";
import type { HostSummary, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";
import { CommandPalette } from "./CommandPalette";

await ensureNamespaces(DIALOG_NAMESPACES.commandPalette);

const initial = getState();
const item = (approvalId: string, approvalKind: ApprovalItem["approvalKind"]): ApprovalItem => ({
  kind: "approval",
  itemId: `i_${approvalId}`,
  approvalId,
  approvalKind,
  prompt: `run ${approvalId}`,
  options: [],
});

function seed(...approvals: ApprovalItem[]): void {
  const log: ThreadLog = {
    ...createThreadLog(),
    loaded: true,
    turns: [
      {
        id: "turn",
        startedAt: "",
        status: "running",
        usage: null,
        changes: null,
        items: approvals,
      },
    ],
  };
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
        last_activity: "2026-01-01T00:00:00Z",
        waits: [],
      } as unknown as ThreadSummary,
    },
    logs: { t1: log },
    ui: { ...getState().ui, route: { kind: "thread", threadId: "t1" }, paletteOpen: false },
  });
}
const palette = (paletteOpen: boolean) =>
  act(() => store.setState({ ...getState(), ui: { ...getState().ui, paletteOpen } }));
/** Another window answers it. */
const settle = (approvalId: string) =>
  act(() => {
    const log = getState().logs.t1 as ThreadLog;
    const approvals = { ...log.approvals, [approvalId]: { status: "resolved" as const } };
    store.setState({ ...getState(), logs: { t1: { ...log, approvals } } });
  });
const row = (name: RegExp) =>
  [...document.querySelectorAll<HTMLElement>("[data-slot=command-item]")].find((entry) =>
    name.test(entry.textContent ?? ""),
  );
const APPROVE = /^Approve/;
const DENY = /^Deny/;

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  answerApproval.mockClear();
  store.setState(initial);
});

describe("Approve and Deny in the palette", () => {
  it("answer the request on screen when it opened, and go once that one is settled", async () => {
    seed(item("a", "command"), item("b", "command"));
    render(
      <main>
        <ApprovalCard threadId="t1" />
        <CommandPalette />
      </main>,
    );
    palette(true);
    expect(row(APPROVE)).toBeTruthy();
    settle("a");
    // B waits, and its card is there now; nobody chose anything for it.
    expect(row(APPROVE)).toBeUndefined();
    expect(row(DENY)).toBeUndefined();

    // Opened again, with B on screen, it is about B.
    palette(false);
    await waitFor(() => expect(document.querySelector("main")?.closest("[inert]")).toBeNull());
    palette(true);
    fireEvent.click(row(APPROVE) as HTMLElement);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "b", "approve");
  });

  it("are not offered for a request whose card is not on screen", () => {
    seed(item("a", "command"));
    render(<CommandPalette />);
    palette(true);
    expect(row(APPROVE)).toBeUndefined();
  });

  it("offer no Approve for a question, which has fields of its own", () => {
    seed(item("a", "question"));
    render(
      <main>
        <ApprovalCard threadId="t1" />
        <CommandPalette />
      </main>,
    );
    palette(true);
    expect(row(DENY)).toBeTruthy();
    expect(row(APPROVE)).toBeUndefined();
  });
});
