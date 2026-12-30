// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { DamagedThread } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const fake = vi.hoisted(() => ({
  request: vi.fn(),
  retryThreadList: vi.fn(async () => undefined),
}));
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  clientFor: () => ({ request: fake.request }),
  retryThreadList: fake.retryThreadList,
}));

import { readExport, rowsLeftOut, tryAgain } from "./unreadableWork";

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
beforeEach(() => fake.request.mockReset());
afterEach(() => fake.retryThreadList.mockClear());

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

describe("trying a conversation again", () => {
  it("reads the thread list once it can be read, so it is there at once", async () => {
    fake.request.mockResolvedValueOnce({ type: "ack" });
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    expect(fake.retryThreadList).toHaveBeenCalledWith("local");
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
    fake.request.mockRejectedValueOnce(refusal("not_found", "Not awaiting recovery."));
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    expect(fake.retryThreadList).toHaveBeenCalled();
  });

  it("asks the computer's list when no answer came", async () => {
    const lost = () => new ReinRequestError(clientProto("internal", "unreadable"));
    fake.request
      .mockRejectedValueOnce(lost())
      .mockResolvedValueOnce({ type: "damaged_threads", threads: [] });
    expect(await tryAgain("local", "t_1")).toEqual({ to: "readable" });
    fake.request
      .mockRejectedValueOnce(lost())
      .mockResolvedValueOnce({ type: "damaged_threads", threads: [thread] });
    expect(await tryAgain("local", "t_1")).toMatchObject({ to: "unknown" });
  });
});
