// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { DamagedThread, ThreadSummary } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

/** A computer's client: what it lists, how it answers, and the end of its connection. */
type Fake = {
  request: ReturnType<typeof vi.fn>;
  onSessionEnd: (listener: () => void) => () => void;
  end: () => void;
  damaged: DamagedThread[];
  answer: Record<string, (body: { thread_id: string }) => unknown>;
};
const fake = vi.hoisted(() => ({
  clients: {} as Record<string, unknown>,
  openThread: vi.fn(),
  saveFile: vi.fn(),
  /** "native" is a phone app, whose share sheet takes the file. */
  route: null as "native" | null,
  shareFile: vi.fn(),
}));
vi.mock("@/lib/platform/share", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/share")>()),
  shareRoute: () => fake.route,
  shareFile: fake.shareFile,
}));
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    clientFor: (key: string) => fake.clients[key] ?? null,
    openThread: fake.openThread,
    // The next list: without what the computer can read again.
    retryThreadList: async (key: string) => {
      const { damaged } = fake.clients[key] as Fake;
      actual.patchMachine(key, (slice) => ({
        damagedThreads: damaged.length,
        threads: { ...slice.threads, t_1: { thread_id: "t_1" } as ThreadSummary },
      }));
    },
  };
});
vi.mock("@/features/attachments/download", () => ({ saveFile: fake.saveFile }));

import { emptySlice, getState, store } from "@/lib/store/appStore";
import { UnreadableDialogHost, UnreadableEnd, UnreadableRoom } from "./UnreadableThreads";

const STUDIO = "machine:studio";
const initial = getState();

const saved = (id: string, patch: Partial<DamagedThread> = {}): DamagedThread => ({
  thread_id: id,
  title: `Conversation ${id}`,
  project_path: "/home/me/code/api",
  workspace_path: "/home/me/rein/worktrees/api-1",
  last_activity: "2026-12-29T10:00:00Z",
  reason: "lifecycle",
  message: "The saved history of this thread could not be read.",
  ...patch,
});

function computer(key: string, damaged: DamagedThread[]): Fake {
  const ends = new Set<() => void>();
  const client: Fake = {
    damaged,
    answer: {},
    end: () => {
      for (const listener of [...ends]) listener();
    },
    onSessionEnd: (listener) => {
      ends.add(listener);
      return () => ends.delete(listener);
    },
    request: vi.fn(async (body: { type: string; thread_id: string }) => {
      const own = client.answer[body.type];
      if (own) return own(body);
      if (body.type === "list_damaged_threads") {
        return { type: "damaged_threads", threads: client.damaged };
      }
      client.damaged = client.damaged.filter((thread) => thread.thread_id !== body.thread_id);
      return { type: "ack" };
    }),
  };
  fake.clients[key] = client;
  return client;
}

/** The computer in front has `front` of them, and Studio, when connected, `studio`. */
function connect(front: number | null, studio?: number | null): void {
  const slice = emptySlice();
  slice.connection = { ...slice.connection, status: "online" };
  slice.damagedThreads = studio ?? null;
  store.setState({
    ...initial,
    focus: "local",
    connection: { ...initial.connection, status: "online" },
    damagedThreads: front,
    machines: {
      local: { name: "Desk" },
      [STUDIO]: { name: "Studio" },
    } as never,
    elsewhere: studio === undefined ? {} : { [STUDIO]: slice },
  });
}

const show = () =>
  render(
    <>
      <UnreadableEnd isListed />
      <UnreadableDialogHost />
    </>,
  );
const line = () => screen.queryByRole("button", { name: /could not be read$/ });
async function openIt(): Promise<HTMLElement> {
  fireEvent.click(line() as HTMLElement);
  return screen.findByRole("dialog", { name: "Conversations that could not be read" });
}
const row = async (name: string) => screen.findByRole("listitem", { name });

beforeAll(async () => {
  installPopupStubs();
  await ensureNamespaces(["shell", "common", "sidebar", "dialogs"]);
});
beforeEach(() => {
  fake.clients = {};
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  fake.openThread.mockClear();
  fake.saveFile.mockClear();
  fake.shareFile.mockReset();
  fake.route = null;
  act(() => store.setState(initial));
});

describe("the line for conversations that could not be read (ADR-302)", () => {
  it("stands only while a computer that tells this device has some", () => {
    // A guest, a device without full access, an older daemon.
    connect(null, null);
    show();
    expect(line()).toBeNull();
    act(() => connect(0, 0));
    expect(line()).toBeNull();
    act(() => connect(1, 0));
    expect(line()?.textContent).toBe("1 conversation could not be read");
    act(() => connect(1, 2));
    expect(line()?.textContent).toBe("3 conversations could not be read");
  });

  it("waits for the list, and is in one place only", () => {
    connect(1);
    const { rerender } = render(<UnreadableEnd isListed={false} />);
    expect(line()).toBeNull();
    // Free room over the folded sections takes it; without any it is at the end.
    const height = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect");
    height.mockReturnValue({ height: 34 } as DOMRect);
    rerender(
      <>
        <div data-testid="room">
          <UnreadableRoom />
        </div>
        <UnreadableEnd isListed />
      </>,
    );
    expect(screen.getAllByRole("button")).toHaveLength(1);
    expect(screen.getByTestId("room").contains(line())).toBe(true);
    cleanup();
    height.mockReturnValue({ height: 20 } as DOMRect);
    render(
      <>
        <div data-testid="room">
          <UnreadableRoom />
        </div>
        <UnreadableEnd isListed />
      </>,
    );
    expect(screen.getAllByRole("button")).toHaveLength(1);
    expect(screen.getByTestId("room").contains(line())).toBe(false);
  });
});

describe("the line at the end of the list", () => {
  it("does not wait for another computer's list", () => {
    connect(2, 1);
    render(<UnreadableEnd isListed={false} />);
    // Neither list was read: the skeleton stands for both.
    expect(line()).toBeNull();
    act(() => connect(2, 0));
    act(() => store.setState({ ...getState(), lastSyncAt: 1 }));
    // Studio is away and never said anything; the one that has some did.
    expect(line()).not.toBeNull();
    // It has some too, and its list is still on its way.
    act(() => connect(2, 1));
    act(() => store.setState({ ...getState(), lastSyncAt: 1 }));
    expect(line()).toBeNull();
  });

  it("leaves its room to a list that is scrolled to the end", () => {
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(28);
    connect(1);
    const { container } = render(<UnreadableEnd isListed />);
    const sizes = { scrollHeight: 528, clientHeight: 200, scrollTop: 328 };
    for (const [name, value] of Object.entries(sizes)) {
      Object.defineProperty(container, name, { value, writable: true, configurable: true });
    }
    const room = () => container.querySelector(".q-unreadable-end");
    act(() => connect(0));
    expect(line()).toBeNull();
    expect(room()).not.toBeNull();
    // A little up: without the room the list would still jump.
    container.scrollTop = 310;
    fireEvent.scroll(container);
    expect(room()).not.toBeNull();
    container.scrollTop = 300;
    fireEvent.scroll(container);
    expect(room()).toBeNull();
  });
});

describe("the dialog", () => {
  it("says what each one is, why it cannot be read, and what waits with it", async () => {
    connect(3);
    computer("local", [
      saved("t_1", { queued: 2, children: 1, watches: 0 }),
      saved("t_3", { reason: "supervisor", message: "In the computer's own words." }),
      saved("t_2", { title: " ", workspace_path: "/home/me/code/api", reason: "new_reason" }),
    ]);
    show();
    await openIt();
    const first = (await row("Conversation t_1")).textContent ?? "";
    expect(first).toContain("api");
    expect(first).toContain("~/rein/worktrees/api-1");
    expect(first).toContain("Its saved history could not be read.");
    expect(first).toContain(
      "Waiting with it: 2 queued messages, 1 thread that belongs to it, and its worktree.",
    );
    const child = (await row("Conversation t_3")).textContent ?? "";
    expect(child).toContain("The record of its work as a subagent could not be read.");
    expect(child).not.toContain("In the computer's own words.");
    // What the computer does not say is not made up, and a new reason is in its words.
    const second = (await row("Untitled conversation")).textContent ?? "";
    expect(second).toContain("The saved history of this thread could not be read.");
    expect(second).not.toContain("Waiting with it");
    // There is no way to delete one.
    expect(screen.queryByRole("button", { name: /delete|remove|discard/i })).toBeNull();
  });

  it("names each computer, and asks each for its own", async () => {
    connect(1, 1);
    const desk = computer("local", [saved("t_1")]);
    const studio = computer(STUDIO, [saved("t_9")]);
    show();
    await openIt();
    const theirs = await screen.findByRole("region", { name: "Studio" });
    await within(theirs).findByText("Conversation t_9");
    expect(within(theirs).queryByText("Conversation t_1")).toBeNull();
    fireEvent.click(within(theirs).getByRole("button", { name: "Try again" }));
    await within(theirs).findByText(
      "It can be read again now. It works normally after the next start of rein on Studio.",
    );
    const asked = (client: Fake) => client.request.mock.calls.map(([body]) => body.type);
    expect(asked(studio)).toContain("retry_damaged_thread");
    expect(asked(desk)).toEqual(["list_damaged_threads"]);
  });

  it("keeps the row and the line until it closes when the last one can be read again", async () => {
    connect(1);
    computer("local", [saved("t_1")]);
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Try again" }));
    await within(item).findByText(
      "It can be read again now. It works normally after the next start of rein.",
    );
    expect(getState().damagedThreads).toBe(0);
    expect(within(item).queryByRole("button", { name: "Export" })).toBeNull();
    // Behind the dialog, for the focus to come back to.
    expect(document.querySelector(".q-unreadable")).not.toBeNull();
    fireEvent.click(within(item).getByRole("button", { name: "Open" }));
    expect(fake.openThread).toHaveBeenCalledWith("t_1");
    await waitFor(() => expect(document.querySelector(".q-unreadable")).toBeNull());
  });

  it("opens one that no thread list has, such as a subagent's", async () => {
    connect(1);
    computer("local", [saved("t_child")]);
    show();
    await openIt();
    const item = await row("Conversation t_child");
    fireEvent.click(within(item).getByRole("button", { name: "Try again" }));
    fireEvent.click(await within(item).findByRole("button", { name: "Open" }));
    expect(getState().threads.t_child).toBeUndefined();
    expect(fake.openThread).toHaveBeenCalledWith("t_child");
  });

  it("says so when it still cannot be read, and keeps both actions", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    desk.answer.retry_damaged_thread = () => {
      throw new ReinRequestError({
        ...clientProto("internal", "unreadable"),
        client: undefined,
        code: "conflict",
        message: "The saved conversation still cannot be read. Its data has been kept.",
      } as never);
    };
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Try again" }));
    await within(item).findByText("It still can't be read. Nothing was changed, and it is kept.");
    for (const name of ["Export", "Try again"]) {
      const button = within(item).getByRole("button", { name });
      expect(button.getAttribute("aria-disabled")).not.toBe("true");
    }
  });

  it("forgets how it went once the daemon started again", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    act(() => store.setState({ ...getState(), daemonBootId: "first" }));
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Try again" }));
    const promise = /works normally after the next start/;
    await within(item).findByText(promise);
    // It started, and could not read this one: it waits again, with both actions.
    desk.damaged = [saved("t_1")];
    act(() => store.setState({ ...getState(), daemonBootId: "second", damagedThreads: 1 }));
    await waitFor(() =>
      expect(within(item).getByRole("button", { name: "Try again" })).toBeTruthy(),
    );
    expect(within(item).queryByText(promise)).toBeNull();
  });

  it("lets a repaired row go once the daemon read it at its start", async () => {
    connect(1);
    computer("local", [saved("t_1")]);
    act(() => store.setState({ ...getState(), daemonBootId: "first" }));
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Try again" }));
    await within(item).findByText(/works normally after the next start/);
    act(() => store.setState({ ...getState(), daemonBootId: "second" }));
    expect(await screen.findByText("Every conversation can be read")).toBeTruthy();
    expect(screen.queryByText("Conversation t_1")).toBeNull();
  });

  it("puts the focus on the next row, not on a button, when its own is repaired elsewhere", async () => {
    connect(2);
    const desk = computer("local", [saved("t_1"), saved("t_2")]);
    show();
    await openIt();
    const first = await row("Conversation t_1");
    const second = await row("Conversation t_2");
    act(() => within(first).getByRole("button", { name: "Try again" }).focus());
    desk.damaged = [saved("t_2")];
    act(() => store.setState({ ...getState(), damagedThreads: 1 }));
    await waitFor(() => expect(first.isConnected).toBe(false));
    expect(document.activeElement).toBe(second);
    // The last one goes too: the focus stays in the dialog.
    act(() => within(second).getByRole("button", { name: "Export" }).focus());
    desk.damaged = [];
    act(() => store.setState({ ...getState(), damagedThreads: 0 }));
    await waitFor(() => expect(second.isConnected).toBe(false));
    expect(document.activeElement).toBe(screen.getByRole("region", { name: "Conversations" }));
  });

  it("says that nothing is left when another device repaired the last one", async () => {
    connect(1);
    computer("local", []);
    show();
    await openIt();
    expect(await screen.findByText("Every conversation can be read")).toBeTruthy();
  });

  it("offers another try when the list could not be read", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    desk.answer.list_damaged_threads = () => {
      throw new Error("disk");
    };
    show();
    await openIt();
    expect((await screen.findByRole("alert")).textContent).toContain("The list could not be read");
    delete desk.answer.list_damaged_threads;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await row("Conversation t_1");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("holds both actions while the computer is away, and reads again when it is back", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    show();
    await openIt();
    const item = await row("Conversation t_1");
    const status = (to: "online" | "offline") =>
      act(() =>
        store.setState({ ...getState(), connection: { ...getState().connection, status: to } }),
      );
    status("offline");
    expect(screen.getByText(/^Desk can't be reached right now\. Export and/)).toBeTruthy();
    const again = within(item).getByRole("button", { name: "Try again" });
    expect(again.getAttribute("aria-disabled")).toBe("true");
    const before = desk.request.mock.calls.length;
    fireEvent.click(again);
    expect(desk.request.mock.calls).toHaveLength(before);
    status("online");
    await waitFor(() => expect(desk.request.mock.calls).toHaveLength(before + 1));
    expect(again.getAttribute("aria-disabled")).not.toBe("true");
  });

  it("hides them when this device may not see them any more", async () => {
    connect(1);
    computer("local", [saved("t_1")]);
    show();
    await openIt();
    await row("Conversation t_1");
    act(() => connect(null));
    expect(screen.queryByText("Conversation t_1")).toBeNull();
    expect(screen.getByText("This device cannot see them any more")).toBeTruthy();
  });
});

describe("exporting from the dialog", () => {
  const whole = {
    type: "damaged_thread_export",
    events: [{ seq: 1, event: {} }],
    next_seq: 3,
    more: false,
    note: "Kept. Unreadable event sequences [2, 3] were omitted.",
  };

  it("saves one file and says how many rows are not in it", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    desk.answer.export_damaged_thread = () => whole;
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Export" }));
    await within(item).findByText("Exported. 2 rows could not be read and are not in the file.");
    expect(fake.saveFile).toHaveBeenCalledTimes(1);
    expect(fake.saveFile.mock.calls[0]?.[1]).toBe("Conversation t_1.json");
  });

  it("shares nothing when the connection ends while the phone prepares the file", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    desk.answer.export_damaged_thread = () => whole;
    fake.route = "native";
    // Every row is here, and the file is being turned into text, until it is given up.
    const givenUp = vi.fn();
    fake.shareFile.mockImplementation(
      (_file: File, signal: AbortSignal) =>
        new Promise((resolve) => {
          signal.addEventListener("abort", () => {
            givenUp();
            resolve("cancelled");
          });
        }),
    );
    show();
    await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Export" }));
    await waitFor(() => expect(fake.shareFile).toHaveBeenCalledTimes(1));
    // All that a device sees at first when its access is taken away.
    act(() => desk.end());
    expect(givenUp).toHaveBeenCalledTimes(1);
    await within(item).findByText(/^The connection to Desk was lost, so no file was saved\./);
  });

  it("saves nothing once the dialog closed or the connection went", async () => {
    connect(1);
    const desk = computer("local", [saved("t_1")]);
    let answer: (value: unknown) => void = () => undefined;
    desk.answer.export_damaged_thread = () => new Promise((resolve) => (answer = resolve));
    show();
    const dialog = await openIt();
    const item = await row("Conversation t_1");
    fireEvent.click(within(item).getByRole("button", { name: "Export" }));
    // The other action waits for this one.
    expect(
      within(item).getByRole("button", { name: "Try again" }).getAttribute("aria-disabled"),
    ).toBe("true");
    act(() => desk.end());
    await within(item).findByText(/^The connection to Desk was lost, so no file was saved\./);
    await act(async () => answer(whole));
    expect(fake.saveFile).not.toHaveBeenCalled();

    fireEvent.click(within(item).getByRole("button", { name: "Export" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    await act(async () => answer(whole));
    expect(fake.saveFile).not.toHaveBeenCalled();
  });
});
