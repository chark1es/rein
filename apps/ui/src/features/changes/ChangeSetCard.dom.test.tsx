// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ClientRequest, FsTurnFile } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";

const daemon = vi.hoisted(() => ({
  asked: 0,
  fails: false,
  line: "first line",
  working: false,
  /** The version a diff says it was made from; none from an older daemon. */
  etag: null as string | null,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({}),
  frontMachine: () => "A",
  openInIde: () => undefined,
  getState: () => ({
    logs: { t: { turns: [{ id: "turn_2", status: daemon.working ? "running" : "completed" }] } },
  }),
  getClient: () => ({
    diffEtagsSupported: daemon.etag !== null,
    request: async (request: ClientRequest & { path: string }) => {
      daemon.asked += 1;
      if (daemon.fails) throw new Error("offline");
      return {
        type: "fs_diff",
        diff: {
          path: request.path,
          against: { kind: "head" },
          label: "Turn",
          before: null,
          after: `${daemon.line}\n`,
          binary: false,
          too_large: false,
          note: null,
          ...(daemon.etag === null ? {} : { after_etag: daemon.etag }),
        },
      };
    },
  }),
}));

import { CARD_FILES, ChangeSetCard } from "./ChangeSetCard";
import { forgetTurnDiffs } from "./diffCache";
import type { ChangesThread } from "./store";

await ensureNamespaces(["thread", "ide"]);

const summary = { thread_id: "t", host: "h", workspace_path: "/w" } as ChangesThread;

function turn(count = 1): StreamTurn {
  const files = Array.from(
    { length: count },
    (_, index): FsTurnFile => ({
      path: `src/f${String(index).padStart(3, "0")}.ts`,
      added: 1,
      removed: 0,
      before_etag: null,
      after_etag: `e${index}`,
      baseline: "absent",
    }),
  );
  return {
    id: "turn_1",
    changes: { thread_id: "t", turn_id: "turn_1", files, complete: true, note: null },
  } as unknown as StreamTurn;
}

beforeEach(() => {
  forgetTurnDiffs();
  Object.assign(daemon, {
    asked: 0,
    fails: false,
    line: "first line",
    working: false,
    etag: null,
  });
});
afterEach(cleanup);

describe("the change-set card", () => {
  it("shows its diff at once when it scrolls back into view, without asking again", async () => {
    const first = render(<ChangeSetCard turn={turn()} summary={summary} />);
    await screen.findByText("first line");
    first.unmount();
    // A log read again brings new objects that say the same.
    const { container } = render(<ChangeSetCard turn={turn()} summary={{ ...summary }} />);
    expect(screen.getByText("first line")).toBeTruthy();
    expect(container.querySelector(".q-hunk-skel")).toBeNull();
    expect(daemon.asked).toBe(1);
  });

  it("reads again behind a diff it read while an agent worked", async () => {
    daemon.working = true;
    daemon.line = "half way";
    render(<ChangeSetCard turn={turn()} summary={summary} />);
    await screen.findByText("half way");
    cleanup();
    Object.assign(daemon, { working: false, line: "first line" });
    render(<ChangeSetCard turn={turn()} summary={summary} />);
    expect(screen.getByText("half way")).toBeTruthy();
    await screen.findByText("first line");
    expect(daemon.asked).toBe(2);
  });

  it("reads again behind a diff of a later version of its file", async () => {
    // A later turn, long over, changed what this one had left.
    Object.assign(daemon, { etag: "of a later turn", line: "changed since" });
    render(<ChangeSetCard turn={turn()} summary={summary} />);
    await screen.findByText("changed since");
    cleanup();
    Object.assign(daemon, { etag: "e0", line: "first line" });
    render(<ChangeSetCard turn={turn()} summary={summary} />);
    await screen.findByText("first line");
    expect(daemon.asked).toBe(2);
    cleanup();
    // This one is what the turn left: it needs no other read.
    render(<ChangeSetCard turn={turn()} summary={summary} />);
    expect(screen.getByText("first line")).toBeTruthy();
    expect(daemon.asked).toBe(2);
  });

  it("does not load forever when the diff cannot be read", async () => {
    daemon.fails = true;
    const { container } = render(<ChangeSetCard turn={turn()} summary={summary} />);
    expect(container.querySelector(".q-hunk-skel")).toBeTruthy();
    await waitFor(() => expect(container.querySelector(".q-hunk-skel")).toBeNull());
  });

  it("names the first files of a long list and the rest on request", async () => {
    render(<ChangeSetCard turn={turn(CARD_FILES + 5)} summary={summary} />);
    await screen.findByText("first line");
    expect(screen.queryByText("f024.ts")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show all 25 files" }));
    expect(screen.getByText("f024.ts")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Show less" }));
    expect(screen.queryByText("f024.ts")).toBeNull();
  });
});
