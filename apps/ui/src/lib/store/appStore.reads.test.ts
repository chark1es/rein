// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

import { coverApproval, installApprovalInSight } from "@/test/inSight";

/** A client whose events and answers the test hands over one at a time. */
const fake = vi.hoisted(() => {
  const events: Array<(envelope: unknown) => void> = [];
  const holder = { answer: async (_body: { type: string }): Promise<unknown> => ({ type: "ok" }) };
  const none = () => () => undefined;
  const client = {
    request: (body: { type: string }) => holder.answer(body),
    onStatus: none,
    onEvent: (listener: (envelope: unknown) => void) => {
      events.push(listener);
      return () => undefined;
    },
    onReady: none,
    onHostUpdateAvailable: none,
    onHostLoad: none,
    onThreadGroupsChanged: none,
    onMachineAppearance: none,
    start: () => undefined,
    stop: () => undefined,
    seedCursor: () => undefined,
    cursor: () => ({ journalId: null, seq: 0 }),
    setBackground: () => undefined,
    isBackground: () => false,
    clientMessageIds: true,
    goesOnFrom: () => true,
    threadWatch: true,
    threadTail: true,
    followThreads: () => undefined,
  };
  return { client, events, holder };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({
    remote: false,
    secure: false,
    localSecure: false,
    mock: false,
    pairing: null,
    token: "t",
  }),
}));
vi.mock("@/lib/platform/phoneStart", async (original) => ({
  ...(await original<typeof import("@/lib/platform/phoneStart")>()),
  needsComputer: () => false,
}));

const summary = {
  thread_id: "t1",
  title: "x",
  host: "h",
  queued_count: 0,
  pending_guest_requests: 0,
  workspace_path: "/w",
  parent_thread_id: null,
};
const started = {
  seq: 1,
  event: {
    type: "turn_started",
    thread_id: "t1",
    turn_id: "turn1",
    started_at: "2026-01-01T00:00:00Z",
  },
};
const delta = (seq: number, text: string) => ({
  seq,
  event: { type: "message_delta", thread_id: "t1", turn_id: "turn1", item_id: "i1", text },
});
const ask = (seq: number, id: string, prompt: string) => ({
  seq,
  event: {
    type: "approval_requested",
    thread_id: "t1",
    turn_id: "turn1",
    approval_id: id,
    kind: "command",
    prompt,
    options: [],
  },
});
const page = (events: Array<{ seq: number }>) => ({
  type: "thread",
  summary,
  events,
  next_seq: events.at(-1)?.seq ?? 0,
  more: false,
});

let app: typeof import("./appStore");

beforeEach(async () => {
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
  fake.events.length = 0;
  vi.resetModules();
  app = await import("./appStore");
  app.startConnection();
  app.store.setState({
    ...app.getState(),
    threads: { t1: summary as never },
    connection: { ...app.getState().connection, status: "online" },
  });
});

const texts = () =>
  (app.getState().logs.t1?.turns ?? [])
    .flatMap((turn) => turn.items)
    .map((item) => ("text" in item ? item.text : item.kind));

describe("a read that overtakes live events", () => {
  it("does not show text twice that the read already held", async () => {
    fake.holder.answer = async (body) => {
      if (body.type !== "get_thread") return { type: "ok" };
      return page([started, delta(2, "one "), delta(3, "two ")]);
    };
    await app.loadThread("t1");
    // The same events, still waiting for their frame when the read landed.
    for (const listener of fake.events) {
      listener(delta(3, "two "));
      listener(delta(4, "three"));
    }
    app.flushEvents();
    expect(texts()).toEqual(["one two three"]);
  });
});

describe("a summary that came while the thread was being read", () => {
  /** Reads t1 slowly; what it answers and what arrives meanwhile are the test's. */
  async function overtaken(seq: number | null, answer: { seq: number }[]) {
    let land: (value: unknown) => void = () => undefined;
    fake.holder.answer = (body) =>
      body.type === "get_thread"
        ? new Promise((resolve) => {
            land = resolve;
          })
        : Promise.resolve({ type: "ok" });
    const reading = app.loadThread("t1");
    const news = { ...summary, type: "thread_upserted", title: "newer" };
    if (seq !== null) for (const listener of fake.events) listener({ seq, event: news });
    land(page(answer));
    await reading;
    return app.getState().threads.t1?.title;
  }

  it("is not replaced by the page's older one", async () => {
    expect(await overtaken(9, [started, delta(2, "one ")])).toBe("newer");
    // A later list from before it does not bring the old one back either.
    expect(app.getState().threadSeqs.t1).toBe(9);
  });

  it("stays when the page's events reach past it: the page's summary was taken before them", async () => {
    expect(await overtaken(2, [started, delta(3, "one ")])).toBe("newer");
    expect(app.getState().threadSeqs.t1).toBe(2);
  });

  it("is the page's when none came", async () => {
    expect(await overtaken(null, [started, delta(3, "one ")])).toBe("x");
  });
});

describe("a message sent while the thread is being read", () => {
  it("is still there when the read lands", async () => {
    let land: (value: unknown) => void = () => undefined;
    fake.holder.answer = (body) =>
      body.type === "get_thread"
        ? new Promise((resolve) => {
            land = resolve;
          })
        : new Promise(() => undefined);
    const reading = app.loadThread("t1");
    void app.sendMessage("t1", "typed while loading");
    const waiting = () => app.getState().logs.t1?.pending.map((message) => message.text);
    expect(waiting()).toEqual(["typed while loading"]);
    land(page([started, delta(2, "one ")]));
    await reading;
    expect(waiting()).toEqual(["typed while loading"]);
  });
});

describe("the approve and deny shortcuts", () => {
  const sent: string[] = [];
  beforeEach(async () => {
    sent.length = 0;
    fake.holder.answer = (body) => {
      if (body.type === "get_thread")
        return Promise.resolve(page([started, ask(2, "A", "ls"), ask(3, "B", "rm -rf build")]));
      if (body.type === "respond_approval") {
        sent.push((body as unknown as { approval_id: string }).approval_id);
        return new Promise(() => undefined);
      }
      return Promise.resolve({ type: "ok" });
    };
    await app.loadThread("t1");
    app.store.setState({
      ...app.getState(),
      ui: { ...app.getState().ui, route: { kind: "thread", threadId: "t1" } },
    });
  });

  it("never answer a request behind the one on screen", async () => {
    const { runCommand } = await import("@/hooks/use-keyboard-shortcuts");
    const { offerAnswer } = await import("@/hooks/approvalShortcut");
    const { answerApproval } = await import("@/lib/answerApproval");
    // Both cards, ready to answer: the rule itself is what keeps B out.
    for (const id of ["A", "B"])
      offerAnswer(id, (decision) => void answerApproval("t1", id, decision));
    installApprovalInSight();
    document.body.innerHTML = ["A", "B"]
      .map(
        (id) =>
          `<section data-approval-answerable="${id}"><div data-approval-asks></div></section>`,
      )
      .join("");
    expect(runCommand("approval.approve")).toBe(true);
    // B's text could be read from here on.
    coverApproval(document.querySelector('[data-approval-answerable="B"] [data-approval-asks]'));
    // A's card stays until its answer lands: a second press is not for B.
    expect(runCommand("approval.approve")).toBe(false);
    expect(runCommand("approval.deny")).toBe(false);
    expect(sent).toEqual(["A"]);
  });

  it("leave a saved copy alone, whose card has no command on it", () => {
    const log = app.getState().logs.t1;
    expect(app.answerableApprovalIn(log)).toBe("A");
    expect(app.answerableApprovalIn({ ...(log as NonNullable<typeof log>), cached: true })).toBe(
      null,
    );
  });
});
