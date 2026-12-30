// @vitest-environment jsdom
import { renderHook } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { DamagedThread } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const fake = vi.hoisted(() => ({
  request: vi.fn(),
  retryThreadList: vi.fn(async () => undefined),
  saveFile: vi.fn(),
}));
vi.mock("@/features/attachments/download", () => ({ saveFile: fake.saveFile }));
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  clientFor: () => ({ request: fake.request }),
  retryThreadList: fake.retryThreadList,
}));

import { getState, store } from "@/lib/store/appStore";
import { useRepaired } from "./repaired";
import { handOver, readExport, rowsLeftOut, TooLarge, tryAgain } from "./unreadableWork";

const thread: DamagedThread = {
  thread_id: "t_1",
  title: "Fix a/b: the race?",
  reason: "lifecycle",
  message: "The saved history of this thread could not be read.",
};
const app = { request: fake.request } as unknown as Parameters<typeof readExport>[0];
const page = (seqs: number[], next_seq: number, more: boolean, note = "Kept.") => ({
  type: "damaged_thread_export",
  events: seqs.map((seq) => ({ seq, event: { type: "note" } })),
  next_seq,
  more,
  note,
});
const refusal = (code: "conflict" | "not_found", message: string) =>
  new ReinRequestError({
    ...clientProto("internal", "unreadable"),
    client: undefined,
    code,
    message,
  } as never);
const text = (file: File) =>
  new Promise<string>((resolve) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.readAsText(file);
  });

beforeAll(() => ensureNamespaces(["dialogs"]));
// In braces: a function that `beforeEach` returns is called after the test, and
// `mockReset` returns the mock.
beforeEach(() => {
  fake.request.mockReset();
});
afterEach(() => {
  fake.retryThreadList.mockClear();
});

describe("exporting a conversation that could not be read (ADR-302)", () => {
  it("puts every page into one file, and counts the rows that are not in it", async () => {
    fake.request
      .mockResolvedValueOnce(
        page([1, 3], 4, true, "Kept. Unreadable event sequences [2, 4] were omitted."),
      )
      .mockResolvedValueOnce(
        page([], 5, true, "Kept. Unreadable event sequences [5] were omitted."),
      )
      .mockResolvedValueOnce(page([6], 6, false));
    const { file, leftOut } = await readExport(app, thread, new AbortController().signal);
    expect(fake.request.mock.calls.map(([body]) => body.after_seq)).toEqual([0, 4, 5]);
    expect(leftOut).toBe(3);
    // A name that Windows takes too.
    expect(file.name).toBe("Fix a b the race.json");
    const whole = JSON.parse(await text(file));
    expect(whole.events.map((row: { seq: number }) => row.seq)).toEqual([1, 3, 6]);
    expect(whole.unreadable_rows).toEqual([2, 4, 5]);
    expect(whole.conversation).toEqual(thread);
  });

  it("believes the daemon's own number of rows over its words (ADR-325)", async () => {
    fake.request
      .mockResolvedValueOnce({
        ...page([1], 4, true, "Unreadable event sequences [2, 3, 4] were omitted."),
        omitted_count: 3,
      })
      // Worded another way, and none on the last page though it has brackets.
      .mockResolvedValueOnce({ ...page([7], 7, true, "Two rows are missing."), omitted_count: 2 })
      .mockResolvedValueOnce({ ...page([8], 8, false, "Kept [1]."), omitted_count: 0 });
    const { leftOut } = await readExport(app, thread, new AbortController().signal);
    expect(leftOut).toBe(5);
  });

  it("makes a whole file of a conversation without a readable row", async () => {
    fake.request.mockResolvedValueOnce(page([], 0, false));
    const { file, leftOut } = await readExport(app, thread, new AbortController().signal);
    expect(JSON.parse(await text(file)).events).toEqual([]);
    expect(leftOut).toBe(0);
    expect(rowsLeftOut("Kept.")).toEqual([]);
  });

  it("stops while a page is on its way, and asks for no other", async () => {
    let answer: (value: unknown) => void = () => undefined;
    fake.request.mockReturnValueOnce(new Promise((resolve) => (answer = resolve)));
    const stopper = new AbortController();
    const made = readExport(app, thread, stopper.signal);
    stopper.abort("connection");
    await expect(made).rejects.toBe("connection");
    answer(page([1], 1, true));
    await Promise.resolve();
    expect(fake.request).toHaveBeenCalledTimes(1);
  });

  it("gives up on a page that leads nowhere instead of asking without end", async () => {
    fake.request.mockResolvedValue(page([], 0, true));
    await expect(readExport(app, thread, new AbortController().signal)).rejects.toThrow(
      "The computer sent the same part twice.",
    );
    expect(fake.request).toHaveBeenCalledTimes(1);
  });
});

describe("an export this device cannot take, or nobody waits for", () => {
  it("stops at the limit while the pages come in", async () => {
    fake.request.mockImplementation(async (body: { after_seq: number }) =>
      page([body.after_seq + 1], body.after_seq + 1, true),
    );
    const { signal } = new AbortController();
    await expect(readExport(app, thread, signal, 250)).rejects.toBeInstanceOf(TooLarge);
    const asked = fake.request.mock.calls.length;
    expect(asked).toBeGreaterThan(1);
    expect(asked).toBeLessThan(10);
  });

  it("counts bytes, not letters", async () => {
    const wide = { ...thread, title: "会".repeat(200) };
    fake.request.mockResolvedValue(page([1], 1, false));
    const { signal } = new AbortController();
    await expect(readExport(app, wide, signal, 600)).rejects.toBeInstanceOf(TooLarge);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("does not hand over a whole file once it was given up", async () => {
    const stopper = new AbortController();
    const file = new File(["{}"], "chat.json");
    expect(await handOver(file, stopper.signal)).toBe("saved");
    stopper.abort("closed");
    expect(await handOver(file, stopper.signal)).toBe("cancelled");
    expect(fake.saveFile).toHaveBeenCalledTimes(1);
  });
});

describe("trying a conversation again", () => {
  it("reads the thread list once it can be read, so it is there at once", async () => {
    fake.request.mockResolvedValueOnce({ type: "ack" });
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    expect(fake.retryThreadList).toHaveBeenCalledWith("local");
  });

  it("forgets what the conversation could not be loaded with, so Open loads it", async () => {
    const before = getState();
    const error = clientProto("not_found", "unreadable");
    store.setState({ ...before, focus: "local", threadErrors: { t_1: error, t_2: error } });
    fake.request.mockRejectedValueOnce(refusal("conflict", "Restart rein to reload it."));
    await tryAgain("local", "t_1");
    expect(Object.keys(getState().threadErrors)).toEqual(["t_1", "t_2"]);
    fake.request.mockResolvedValueOnce({ type: "ack" });
    await tryAgain("local", "t_1");
    expect(Object.keys(getState().threadErrors)).toEqual(["t_2"]);
    store.setState(before);
  });

  it("remembers for that run of the daemon that it takes no message yet", async () => {
    const before = getState();
    store.setState({ ...before, focus: "local", daemonBootId: "first" });
    const isRepaired = (boot: string, id: string) =>
      renderHook(() => useRepaired(boot, id)).result.current !== null;
    fake.request.mockResolvedValueOnce({ type: "ack" });
    await tryAgain("local", "t_kept");
    fake.request.mockRejectedValueOnce(refusal("conflict", "Restart rein to reload it."));
    await tryAgain("local", "t_not");
    store.setState(before);
    expect(isRepaired("first", "t_kept")).toBe(true);
    expect(isRepaired("second", "t_kept")).toBe(false);
    expect(isRepaired("first", "t_not")).toBe(false);
  });

  it("remembers that the work of one stays on hold, which no start changes", async () => {
    const before = getState();
    store.setState({ ...before, focus: "local", daemonBootId: "hold" });
    fake.request.mockResolvedValue({ type: "ack" });
    await tryAgain("local", "t_held", true);
    await tryAgain("local", "t_free");
    store.setState(before);
    const repaired = (id: string) => renderHook(() => useRepaired("hold", id)).result.current;
    expect([repaired("t_held"), repaired("t_free")]).toEqual([
      { isOnHold: true },
      { isOnHold: false },
    ]);
  });

  it("says that it still cannot be read, and leaves the list alone", async () => {
    fake.request.mockRejectedValueOnce(
      refusal("conflict", "The saved conversation still cannot be read. Its data has been kept."),
    );
    expect(await tryAgain("local", "t_1")).toEqual({ to: "still" });
    expect(fake.retryThreadList).not.toHaveBeenCalled();
  });

  it("keeps the computer's own words for a refusal it does not know", async () => {
    fake.request.mockRejectedValueOnce(refusal("conflict", "Restart rein to reload it."));
    expect(await tryAgain("local", "t_1")).toMatchObject({
      to: "unknown",
      why: expect.stringContaining("Restart rein to reload it."),
    });
  });

  it("takes one that another device repaired first for readable", async () => {
    fake.request
      .mockRejectedValueOnce(refusal("not_found", "Not awaiting recovery."))
      .mockResolvedValueOnce({ type: "thread" });
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    expect(fake.retryThreadList).toHaveBeenCalled();
  });

  it("believes only the conversation itself when no answer came", async () => {
    const lost = () => new ReinRequestError(clientProto("internal", "unreadable"));
    const gone = () => refusal("not_found", "No such thread.");
    fake.request.mockRejectedValueOnce(lost()).mockResolvedValueOnce({ type: "thread" });
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    expect(fake.request.mock.calls.at(-1)?.[0]).toMatchObject({
      type: "get_thread",
      thread_id: "t_1",
    });

    // Still set apart.
    fake.request
      .mockRejectedValueOnce(lost())
      .mockRejectedValueOnce(gone())
      .mockResolvedValueOnce({ type: "damaged_threads", threads: [thread] });
    expect(await tryAgain("local", "t_1")).toMatchObject({ to: "unknown" });

    // A backup was put back: not among the unreadable ones, and not there either.
    fake.request
      .mockRejectedValueOnce(lost())
      .mockRejectedValueOnce(gone())
      .mockResolvedValueOnce({ type: "damaged_threads", threads: [] });
    expect(await tryAgain("local", "t_1")).toEqual({
      to: "unknown",
      why: "This conversation is not on the computer any more. It may have gone back to a backup.",
    });

    // Nothing answers: nothing is claimed.
    fake.request.mockRejectedValue(lost());
    expect(await tryAgain("local", "t_1")).toMatchObject({ to: "unknown" });
  });
});
