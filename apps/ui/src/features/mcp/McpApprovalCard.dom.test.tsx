// @vitest-environment jsdom
import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { toast } from "sonner";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { McpApprovalAnnouncer, McpApprovalsAway } from "@/components/shell/McpApprovalNotice";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { keepFocus } from "@/lib/focus";
import { ensureNamespaces } from "@/lib/i18n";
import { getClient, getState, navigate, store } from "@/lib/store/appStore";
import { lastToast } from "@/test/toasts";
import { foldMcpApproval, unfoldMcpApprovals } from "./approvals";
import { McpApprovalCard } from "./McpApprovalCard";
import {
  applyMcpEvent,
  getMcpState,
  loadMcpApprovals,
  resetMcpStore,
  respondMcpApproval,
  setMcpRequesterForTests,
} from "./store";

await ensureNamespaces(["library", "shell"]);

const initial = getState();
const answered: unknown[] = [];
const request = (id: string, tool: string, expiresInMs = 600_000) => ({
  approval_id: id,
  machine: "atlas",
  server: "github",
  tool,
  arguments_preview: "{}",
  requested_at: new Date(Date.now()).toISOString(),
  expires_at: new Date(Date.now() + expiresInMs).toISOString(),
});
const arrive = (...approvals: ReturnType<typeof request>[]) =>
  act(() => {
    for (const approval of approvals) {
      applyMcpEvent({ type: "mcp_share_approval_requested", approval });
    }
  });
const connection = (status: "online" | "offline") =>
  act(() => store.setState({ ...getState(), connection: { ...getState().connection, status } }));
const approve = () => screen.getByRole("button", { name: "Approve once" });

beforeEach(() => {
  vi.useFakeTimers();
  resetMcpStore();
  unfoldMcpApprovals();
  answered.length = 0;
  setMcpRequesterForTests(async (body) => {
    answered.push(body);
    return { type: "ok" } as never;
  });
  connection("online");
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  setMcpRequesterForTests(null);
  resetMcpStore();
  store.setState(initial);
});

describe("a second request behind the first", () => {
  it("is not approved by the Enter that approved the first", async () => {
    const stop = keepFocus();
    try {
      render(
        <main>
          <McpApprovalCard />
        </main>,
      );
      arrive(request("one", "read_file"), request("two", "delete_repo"));
      const first = approve();
      first.focus();
      await act(async () => {
        fireEvent.keyDown(first, { key: "Enter", code: "Enter" });
        first.click();
        fireEvent.keyUp(document.body, { key: "Enter", code: "Enter" });
        await vi.advanceTimersByTimeAsync(200);
      });
      expect(screen.getByText("github__delete_repo")).toBeTruthy();
      // Another button, and the focus is on none.
      expect(approve()).not.toBe(first);
      expect(document.activeElement?.closest("button") ?? null).toBeNull();
      expect(answered).toEqual([
        { type: "respond_approval", approval_id: "one", decision: "approve" },
      ]);
    } finally {
      stop();
    }
  });
});

describe("a double click on a request", () => {
  it("does not approve the next one, which took its place unread", async () => {
    render(<McpApprovalCard />);
    arrive(request("twice_1", "read_file"), request("twice_2", "delete_repo"));
    const tap = (at: number) =>
      act(async () => {
        const button = approve();
        const where = { pointerId: 4, clientX: 80, clientY: 90, detail: 1 };
        for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
          const event = make(button, where);
          Object.defineProperty(event, "timeStamp", { value: at });
          fireEvent(button, event);
        }
      });
    await tap(1_000_000);
    expect(screen.getByText("github__delete_repo")).toBeTruthy();
    await tap(1_000_200);
    expect(answered).toEqual([
      { type: "respond_approval", approval_id: "twice_1", decision: "approve" },
    ]);
    // Read by now, and pressed again.
    await tap(1_005_000);
    expect(answered).toHaveLength(2);
  });
});

describe("a request that another device answers just as it is pressed", () => {
  it("does not hand the press to the one that takes its place", async () => {
    render(<McpApprovalCard />);
    arrive(request("gone_1", "read_file"), request("gone_2", "delete_repo"));
    act(() =>
      applyMcpEvent({
        type: "mcp_share_approval_resolved",
        approval_id: "gone_1",
        decision: "deny",
      }),
    );
    expect(screen.getByText("github__delete_repo")).toBeTruthy();
    const shown = performance.now();
    const tap = (at: number) =>
      act(async () => {
        const button = approve();
        const where = { pointerId: 12, clientX: 520, clientY: 530, detail: 1 };
        for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
          const event = make(button, where);
          Object.defineProperty(event, "timeStamp", { value: at });
          fireEvent(button, event);
        }
      });
    await tap(shown + 40);
    expect(answered).toEqual([]);
    await tap(shown + 5_000);
    expect(answered).toHaveLength(1);
  });
});

describe("the page an approved request goes on to", () => {
  /** Approves a request to unlink a computer, whose answer comes when the test says so. */
  async function approved(meanwhile: () => void) {
    let answer = () => {};
    setMcpRequesterForTests(
      () =>
        new Promise((resolve) => {
          answer = () => resolve({ type: "ack" } as never);
        }),
    );
    act(() => navigate({ kind: "inbox" }));
    render(<McpApprovalCard />);
    arrive({ ...request("unlink", "machine_unlink"), server: "rein" });
    fireEvent.click(approve());
    meanwhile();
    await act(async () => {
      answer();
      await vi.advanceTimersByTimeAsync(0);
    });
    return getState().ui.route;
  }
  const hosts = { kind: "placeholder", surface: "settings", path: "/settings/hosts" };

  it("opens by itself while the person waits for it", async () => {
    expect(await approved(() => undefined)).toMatchObject(hosts);
  });

  it("is only offered to a person who has gone on, so no form is lost", async () => {
    const route = await approved(() => fireEvent.keyDown(document.body, { key: "h" }));
    expect(route).toEqual({ kind: "inbox" });
    const notice = toast.getHistory().at(-1) as { action?: { onClick: () => void } };
    act(() => notice.action?.onClick());
    expect(getState().ui.route).toMatchObject(hosts);
  });
});

describe("a computer whose clock runs behind this device's", () => {
  it("has its requests shown for as long as they wait there", () => {
    const behind = 180_000;
    const clock = vi.spyOn(getClient(), "toDaemonClock");
    clock.mockImplementation((ms = Date.now()) => ms - behind);
    try {
      render(<McpApprovalCard />);
      // Two minutes left there, and over by the time here.
      arrive(request("slow_clock", "read_file", 120_000 - behind));
      expect(screen.queryByText("github__read_file")).not.toBeNull();
      act(() => vi.advanceTimersByTime(119_000));
      expect(screen.queryByText("github__read_file")).not.toBeNull();
      act(() => vi.advanceTimersByTime(1_500));
      expect(screen.queryByText("github__read_file")).toBeNull();
    } finally {
      clock.mockRestore();
    }
  });
});

describe("a request that takes another's place under a finger", () => {
  it("is not approved by the press that began on the other", () => {
    render(<McpApprovalCard />);
    arrive(request("one", "read_file"), request("two", "delete_repo"));
    fireEvent.pointerDown(approve());
    act(() => foldMcpApproval("one"));
    expect(screen.getByText("github__delete_repo")).toBeTruthy();
    fireEvent.click(approve(), { detail: 1 });
    expect(answered).toEqual([]);
  });
});

describe("a request that changes under a held key", () => {
  it("is not approved for another tool than the one it named", () => {
    render(<McpApprovalCard />);
    arrive(request("one", "read_file"));
    const button = approve();
    fireEvent.keyDown(button, { key: " " });
    arrive(request("one", "delete_repo"));
    expect(screen.getByText("github__delete_repo")).toBeTruthy();
    fireEvent.click(approve(), { detail: 0 });
    expect(answered).toEqual([]);
  });
});

describe("a request nobody can answer", () => {
  it("leaves when it runs out, with no word from the computer", () => {
    render(<McpApprovalCard />);
    arrive(request("one", "read_file", 60_000));
    connection("offline");
    expect((approve() as HTMLButtonElement).disabled).toBe(true);
    act(() => vi.advanceTimersByTime(59_000));
    expect(screen.queryByText("github__read_file")).not.toBeNull();
    act(() => vi.advanceTimersByTime(1_500));
    expect(screen.queryByText("github__read_file")).toBeNull();
  });

  it("can be put away offline, unanswered, and brought back", () => {
    render(
      <>
        <McpApprovalCard />
        <McpApprovalsAway />
      </>,
    );
    arrive(request("one", "read_file"));
    connection("offline");
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(screen.queryByText("github__read_file")).toBeNull();
    expect(answered).toEqual([]);
    // A new one is shown: only the one put away stays away.
    arrive(request("two", "write_file"));
    expect(screen.getByText("github__write_file")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "1 tool approval waiting" }));
    expect(screen.getByText("github__read_file")).toBeTruthy();
  });
});

describe("answers that fail", () => {
  const refuse = new Map<string, () => void>();
  const queue = () => getMcpState().approvals.map((approval) => approval.approval_id);
  const resolved = (id: string) =>
    applyMcpEvent({ type: "mcp_share_approval_resolved", approval_id: id, decision: "deny" });

  beforeEach(() => {
    refuse.clear();
    setMcpRequesterForTests((body) => {
      if (body.type !== "respond_approval") {
        return Promise.resolve({ type: "mcp_approvals", approvals: [] } as never);
      }
      return new Promise((_resolve, reject) => {
        refuse.set(body.approval_id, () => reject(new Error("not now")));
      });
    });
    arrive(request("a", "read_file", 60_000), request("b", "write_file"), request("c", "ls"));
  });

  it("puts back each request, whichever answers were on their way together", async () => {
    const first = respondMcpApproval("a", "approve");
    const second = respondMcpApproval("b", "approve");
    expect(queue()).toEqual(["c"]);
    refuse.get("a")?.();
    expect(await first).toBe(false);
    expect(queue()).toEqual(["a", "c"]);
    refuse.get("b")?.();
    expect(await second).toBe(false);
    expect(queue()).toEqual(["a", "b", "c"]);
  });

  it("says the call stays blocked only when the computer said so", async () => {
    const refused = respondMcpApproval("a", "approve");
    refuse.get("a")?.();
    await refused;
    expect(lastToast()).toMatchObject({
      variant: "error",
      description: expect.stringContaining("The call stays blocked."),
    });
    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(clientProto("internal", "closed"))),
    );
    expect(await respondMcpApproval("b", "approve")).toBe(false);
    expect(lastToast()).toMatchObject({
      variant: "info",
      title: "Your answer may not have arrived.",
      description: "If the request is still here, answer it again.",
    });
    expect(queue()).toContain("b");
  });

  it("makes no promise about a request another device answered first, and reads the queue", async () => {
    const left = request("d", "read_file");
    setMcpRequesterForTests((body) =>
      body.type === "respond_approval"
        ? Promise.reject(new ReinRequestError(protoError("not_found", "no longer pending", null)))
        : Promise.resolve({ type: "mcp_approvals", approvals: [left] } as never),
    );
    expect(await respondMcpApproval("a", "deny")).toBe(false);
    expect(lastToast()).toMatchObject({
      variant: "info",
      title: "That request is no longer waiting.",
      description: "It was answered on another device, or it ran out.",
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(queue()).toEqual(["d"]);
  });

  it("brings back nothing else that left the queue meanwhile", async () => {
    const answer = respondMcpApproval("b", "approve");
    resolved("c");
    refuse.get("b")?.();
    await answer;
    expect(queue()).toEqual(["a", "b"]);
  });

  it.each([
    ["was answered elsewhere", () => resolved("a")],
    ["ran out", () => vi.advanceTimersByTime(61_000)],
    ["is no longer listed by the computer", () => loadMcpApprovals()],
  ])("leaves out a request that %s meanwhile", async (_what, happens) => {
    const answer = respondMcpApproval("a", "approve");
    await happens();
    refuse.get("a")?.();
    expect(await answer).toBe(false);
    expect(queue()).not.toContain("a");
  });
});

describe("announcing a request", () => {
  const line = () => document.querySelector("[data-mcp-approval-live]") as HTMLElement;
  const later = () => act(() => vi.advanceTimersByTime(150));

  const resolve = (id: string) =>
    act(() =>
      applyMcpEvent({ type: "mcp_share_approval_resolved", approval_id: id, decision: "deny" }),
    );

  it("says a request as its card appears, in a line that was there before it", () => {
    render(<McpApprovalAnnouncer />);
    const live = line();
    expect(live.getAttribute("aria-live")).toBe("polite");
    expect(live.textContent).toBe("");
    arrive(request("one", "read_file"), request("two", "read_file"));
    later();
    expect(line()).toBe(live);
    expect(live.textContent).toBe("Shared tool approval: atlas wants to run github__read_file");
    // The same tool again reads the same, so the line is emptied in between.
    resolve("one");
    expect(live.textContent).toBe("");
    later();
    expect(live.textContent).toContain("github__read_file");
  });

  it("names the request the card shows, and the next once that one can be answered", () => {
    render(
      <>
        <McpApprovalCard />
        <McpApprovalAnnouncer />
      </>,
    );
    arrive(request("one", "read_file"), request("two", "write_file"), request("three", "ls"));
    later();
    expect(screen.getByText("github__read_file")).toBeTruthy();
    expect(line().textContent).toContain("github__read_file");
    // One further back that goes changes nothing for the first.
    resolve("three");
    expect(line().textContent).toContain("github__read_file");
    act(() => foldMcpApproval("one"));
    later();
    expect(screen.getByText("github__write_file")).toBeTruthy();
    expect(line().textContent).toContain("github__write_file");
    resolve("two");
    expect(line().textContent).toBe("");
  });
});
