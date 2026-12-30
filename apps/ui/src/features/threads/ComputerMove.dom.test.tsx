// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ComputerMove, ThreadSummary } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { emptySlice, getState, openThread, store } from "@/lib/store/appStore";
import { scopedThreadId } from "@/lib/store/machines";
import { ComputerMoveBanner } from "./ComputerMoveBanner";
import { ComputerMoveDialog } from "./ComputerMoveDialog";
import { moveAvailability, moveBlockReason, showComputerMove } from "./computerMove";
import { ThreadMovesSetting } from "./ThreadSettings";

const request = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  openThread: vi.fn(),
  clientFor: () => ({ request }),
  threadTarget: () => ({ key: "local", client: { request }, threadId: "here" }),
}));

const initial = getState();
const thread = { thread_id: "here", harness: "codex" } as ThreadSummary;
const destination = "machine:studio";
const move: ComputerMove = {
  id: "first",
  computer: "studio",
  name: "Studio",
  project_id: "api",
  phase: { state: "pending" },
};
function connect(online: boolean) {
  const slice = emptySlice();
  slice.connection.status = online ? "online" : "offline";
  slice.daemonMachineId = "studio";
  slice.threads.there = { thread_id: "there" } as ThreadSummary;
  store.setState({ ...getState(), elsewhere: { [destination]: slice } });
}

beforeAll(async () => {
  await ensureNamespaces(["settings", "sidebar"]);
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.releasePointerCapture ??= () => {};
  Element.prototype.scrollIntoView ??= () => {};
});
beforeEach(() => {
  store.setState({
    ...initial,
    focus: "local",
    daemonMachineId: "desk",
    threadMoves: true,
    connection: { ...initial.connection, status: "online" },
    threads: { here: thread },
  });
  connect(true);
});
afterEach(() => {
  cleanup();
  store.setState(initial);
  showComputerMove(null);
  vi.clearAllMocks();
});

describe("Move to computer", () => {
  it("changes just this computer’s Labs switch and disables it on an older daemon", async () => {
    store.setState({ ...getState(), threadMoves: null });
    render(<ThreadMovesSetting />);
    const toggle = screen.getByRole("switch", { name: "Move threads between computers" });
    expect(toggle.hasAttribute("disabled")).toBe(true);
    act(() => store.setState({ ...getState(), threadMoves: false }));
    request.mockResolvedValueOnce({
      type: "thread_lifecycle_settings",
      settings: { thread_moves: true },
    });
    await act(async () => {
      fireEvent.click(toggle);
    });
    expect(request).toHaveBeenCalledWith({ type: "set_thread_moves_enabled", enabled: true });
    expect(getState().threadMoves).toBe(true);
    expect(getState().elsewhere[destination]?.threadMoves).toBeNull();
  });
  it("requires an opted-in source and live connections on the viewing device", () => {
    expect(moveAvailability(thread, { ...getState(), threadMoves: null })).toBe("hidden");
    expect(moveAvailability(thread, { ...getState(), threadMoves: false })).toBe("hidden");
    expect(moveAvailability(thread, getState())).toBe("ready");
    connect(false);
    expect(moveAvailability(thread, getState())).toBe("offline");
  });
  it("only offers connected matches, explains old daemons and sends the chosen project id", async () => {
    request.mockResolvedValueOnce({
      targets: [
        {
          ...move,
          reason: null,
          projects: [
            { id: "api", path: "/api" },
            { id: "web", path: "/web" },
          ],
        },
        { computer: "old", name: "Older", projects: [], reason: "update" },
        {
          computer: "unreachable",
          name: "Offline",
          projects: [{ id: "dev", path: "/dev" }],
          reason: null,
        },
      ],
      reason: null,
    });
    render(<ComputerMoveDialog id="here" />);
    const project = await screen.findByRole("combobox", { name: /Project/ });
    expect(screen.getByRole("combobox", { name: /Computer/ }).textContent).toContain("Studio");
    expect(screen.getByText(/Update rein on Older/)).toBeTruthy();
    expect(screen.queryByText("Offline")).toBeNull();
    fireEvent.pointerDown(project, { button: 0, ctrlKey: false, pointerType: "mouse" });
    fireEvent.click(project);
    fireEvent.click(await screen.findByRole("option", { name: /web/ }));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Move thread" }));
    });
    expect(request).toHaveBeenLastCalledWith({
      type: "move_thread_to_computer",
      thread_id: "here",
      computer: "studio",
      project_id: "web",
    });
  });
  it("shows the daemon refusal and hint after submit", async () => {
    request
      .mockResolvedValueOnce({
        targets: [{ ...move, reason: null, projects: [{ id: "api", path: "/api" }] }],
        reason: null,
      })
      .mockRejectedValueOnce(
        new ReinRequestError({
          code: "forbidden",
          message: "This device cannot move threads.",
          hint: "Sign in again.",
        }),
      );
    render(<ComputerMoveDialog id="here" />);
    await screen.findByText("/api");
    fireEvent.click(screen.getByRole("button", { name: "Move thread" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("This device cannot move threads.");
    expect(alert.textContent).toContain("Sign in again.");
  });
  it("explains why a matching computer cannot run the harness", async () => {
    request.mockResolvedValueOnce({
      targets: [{ ...move, reason: "harness_missing", projects: [] }],
      reason: null,
    });
    render(<ComputerMoveDialog id="here" />);
    expect(await screen.findByText(/Codex isn’t installed on Studio/)).toBeTruthy();
    expect(screen.queryByRole("combobox")).toBeNull();
  });
  it.each([
    ["source_disabled", /Labs on the source computer/],
    ["destination_busy", /Studio is busy/],
    ["harness_timeout", /verify Codex on Studio/],
    ["unknown", /declined the move/],
  ] as const)("explains %s in the banner", (reason, words) => {
    render(<ComputerMoveBanner id="here" move={{ ...move, phase: { state: "failed", reason } }} />);
    expect(screen.getByRole("status").textContent).toMatch(words);
  });

  it("keeps the composer open while waiting and cancels just this attempt", async () => {
    render(<ComputerMoveBanner id="here" move={move} />);
    expect(screen.getByRole("status").textContent).toContain("Sending a message keeps it here");
    expect(moveBlockReason(move)).toBeNull();
    await act(async () => {
      fireEvent.click(screen.getByText("Keep it here"));
    });
    expect(request).toHaveBeenCalledWith({
      type: "cancel_thread_move",
      thread_id: "here",
      move_id: "first",
    });
  });
  it("closes the composer through departure and follows the live destination once", () => {
    const leaving: ComputerMove = { ...move, phase: { state: "departing" } };
    const moved: ComputerMove = { ...move, phase: { state: "departed", thread_id: "there" } };
    const { rerender } = render(<ComputerMoveBanner id="here" move={leaving} />);
    expect(moveBlockReason(leaving)).toBe("Moving to Studio…");
    expect(screen.getByRole("status").textContent).toBe(moveBlockReason(leaving));
    act(() => connect(false));
    rerender(<ComputerMoveBanner id="here" move={moved} />);
    expect(moveBlockReason(moved)).toBe("This thread continues on Studio");
    const go = screen.getByText("Open it there");
    expect(go.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(go);
    expect(openThread).not.toHaveBeenCalled();
    act(() => connect(true));
    expect(openThread).toHaveBeenCalledWith(scopedThreadId(destination, "there"));
    act(() => connect(false));
    act(() => connect(true));
    expect(openThread).toHaveBeenCalledTimes(1);
  });
  it("releases the composer after a refusal and offers recovery", () => {
    const failed: ComputerMove = { ...move, phase: { state: "failed", reason: "dirty" } };
    render(<ComputerMoveBanner id="here" move={failed} />);
    expect(moveBlockReason(failed)).toBeNull();
    expect(screen.getByText(/project on Studio has local changes/)).toBeTruthy();
    expect(screen.getByText("Try again")).toBeTruthy();
  });
});
