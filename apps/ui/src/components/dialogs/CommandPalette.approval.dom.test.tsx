// @vitest-environment jsdom
/** What the palette may answer (ADR-322): the request its person had on screen. */
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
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

import { CommandPalette, DIALOG_NAMESPACES } from "@/components/shell/lazyDialogs";
import { ApprovalCard } from "@/components/thread/ApprovalCard";
import { ComposerMenu } from "@/components/thread/ComposerMenu";
import type { HostSummary, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { OPEN_LAYER } from "@/lib/openLayer";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { coverApproval, installApprovalInSight, makeApprovalLong } from "@/test/inSight";
import { installPopupStubs } from "@/test/popups";

await ensureNamespaces([...DIALOG_NAMESPACES.commandPalette, "composer"]);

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

beforeAll(() => {
  installPopupStubs();
  installApprovalInSight();
});
afterEach(() => {
  cleanup();
  answerApproval.mockClear();
  store.setState(initial);
});

/** Waits until the palette's own code is there, and closed again before the next one. */
const loaded = () =>
  waitFor(() => expect(document.querySelector("[data-slot=command-item]")).not.toBeNull());
const gone = () => waitFor(() => expect(document.querySelector(OPEN_LAYER)).toBeNull());
/** The thread as it is, with the palette the app mounts. */
const page = (over?: ReactNode) => (
  <>
    <main>
      <ApprovalCard threadId="t1" />
      {over}
    </main>
    <CommandPalette />
  </>
);

describe("Approve and Deny in the palette", () => {
  // First, while its code has not been loaded by another case.
  it("are not for a request that came under the frame it loads behind", async () => {
    seed(item("a", "command"), item("b", "command"));
    render(page());
    palette(true);
    expect(document.querySelector("[data-slot=command-item]")).toBeNull();
    settle("a");
    await loaded();
    expect(row(APPROVE)).toBeUndefined();
    expect(row(DENY)).toBeUndefined();
  });

  it("answer the request on screen when it was asked for, and go once that is settled", async () => {
    seed(item("a", "command"), item("b", "command"));
    render(page());
    palette(true);
    await loaded();
    expect(row(APPROVE)).toBeTruthy();
    settle("a");
    // B waits, and its card is there now; nobody chose anything for it.
    expect(row(APPROVE)).toBeUndefined();
    expect(row(DENY)).toBeUndefined();

    // Opened again, with B on screen, it is about B.
    palette(false);
    await gone();
    palette(true);
    await loaded();
    fireEvent.click(row(APPROVE) as HTMLElement);
    expect(answerApproval).toHaveBeenCalledExactlyOnceWith("t1", "b", "approve");
  });

  it("are not offered for a request whose card is not on screen", async () => {
    seed(item("a", "command"));
    render(<CommandPalette />);
    palette(true);
    await loaded();
    expect(row(APPROVE)).toBeUndefined();
  });

  it("are not offered for a card under the message box's suggestions", async () => {
    seed(item("a", "command"));
    render(
      page(
        <ComposerMenu
          kind="file"
          rows={[{ kind: "file", id: "a.ts", path: "a.ts" }]}
          activeIndex={0}
          anchor={{ left: 0, bottom: 0 }}
          loading={false}
          error={null}
          workspaceName="w"
          query=""
          isPhone={false}
          indexedCount={1}
          truncated={false}
          listId="list"
          onSelect={() => undefined}
          onHighlight={() => undefined}
          onClose={() => undefined}
        />,
      ),
    );
    palette(true);
    await loaded();
    expect(row(APPROVE)).toBeUndefined();
  });

  it("are not offered for a card whose text a notice covers", async () => {
    seed(item("a", "command"));
    render(page(<div id="notice" />));
    coverApproval(document.querySelector("#notice"));
    palette(true);
    coverApproval(null);
    await loaded();
    expect(row(APPROVE)).toBeUndefined();
  });

  it("offer only Deny for a command whose last lines were never scrolled into view", async () => {
    seed(item("a", "command"));
    render(page());
    makeApprovalLong(300);
    palette(true);
    await loaded();
    expect(row(DENY)).toBeTruthy();
    expect(row(APPROVE)).toBeUndefined();
  });

  it("offer no Approve for a question, which has fields of its own", async () => {
    seed(item("a", "question"));
    render(page());
    palette(true);
    await loaded();
    expect(row(DENY)).toBeTruthy();
    expect(row(APPROVE)).toBeUndefined();
  });
});
