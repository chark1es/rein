// @vitest-environment jsdom
/**
 * Replies that wait on this device and are sent by themselves (ADR-093,
 * ADR-321): only to the computer they were written for, and by one window.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";

type Listener = (value: unknown) => void;
type Body = Record<string, unknown> & { type: string };

const fake = vi.hoisted(() => {
  const config = {
    remote: false,
    secure: true,
    localSecure: true,
    mock: false,
    pairing: null as string | null,
  };
  const pinned: { current: string | null } = { current: "key_a" };
  /** Whether the daemons reached know a repeat by its id. */
  const daemon = { deduplicates: true, answer: async (): Promise<unknown> => undefined };
  const makeClient = () => {
    const sent: Body[] = [];
    const listeners = { status: [] as Listener[], ready: [] as Listener[] };
    const none = () => () => undefined;
    return {
      sent,
      listeners,
      request: async (body: Body) => {
        if (body.type === "list_threads") return { type: "threads", threads: [] };
        if (body.type !== "send_message") return { type: "ack" };
        sent.push(body);
        return daemon.answer();
      },
      onStatus: (listener: Listener) => {
        listeners.status.push(listener);
        return () => undefined;
      },
      onReady: (listener: Listener) => {
        listeners.ready.push(listener);
        return () => undefined;
      },
      onEvent: none,
      onHostUpdateAvailable: none,
      onHostLoad: none,
      onThreadGroupsChanged: none,
      onMachineAppearance: none,
      start: () => undefined,
      stop: () => undefined,
      seedCursor: () => undefined,
      followThreads: () => undefined,
      cursor: () => ({ journalId: null, seq: 0 }),
      goesOnFrom: () => true,
      get clientMessageIds() {
        return daemon.deduplicates;
      },
      threadWatch: false,
      threadTail: false,
    };
  };
  const made: ReturnType<typeof makeClient>[] = [];
  return { config, pinned, daemon, makeClient, made };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => {
    const client = fake.makeClient();
    fake.made.push(client);
    return client;
  },
  readBootConfig: () => ({ ...fake.config }),
}));

vi.mock("@/lib/client/secure", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/client/secure")>()),
  pinnedDaemonKey: () => fake.pinned.current,
}));

vi.mock("@/lib/platform/phoneStart", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/phoneStart")>()),
  needsComputer: () => false,
}));

const HELD = "rein.heldReplies.v1.";
const accepted = { type: "message_accepted", queued_message_id: null, unrecorded: false };

/** A window of the app: its own copy of the modules over the storage all of them share. */
async function openWindow() {
  vi.resetModules();
  const app = await import("./appStore");
  app.startConnection();
  const client = () => {
    const made = fake.made.at(-1);
    if (!made) throw new Error("no client");
    return made;
  };
  let own = client();
  return {
    app,
    /** What its connection was asked to send. */
    sent: () => own.sent.map((body) => body.text),
    /** The window rebuilds its connection, as it does for another pairing. */
    restart: () => {
      app.restartConnection();
      own = client();
    },
    /** The daemon answers: online, then its hello. */
    connect: (journalId: string | null) => {
      const online = { status: "online", attempt: 0, transport: "mock", lastConnectedAt: 1 };
      for (const listener of own.listeners.status) listener({ ...online, error: null });
      for (const listener of own.listeners.ready) {
        listener({
          reconnected: false,
          hosts: [],
          localHostId: "host",
          daemonTimezone: "",
          threadLifecycle: 3,
          serverVersion: "test",
          selfUpdate: null,
          deviceId: "dev",
          daemonMachineId: null,
          journalId,
          snapshotRequired: false,
          resumedFrom: null,
          followedThreads: null,
          daemonBootId: null,
        });
      }
    },
    rows: () => app.getState().logs.t_1?.pending ?? [],
  };
}

/** Long enough for whatever is going to be sent to be sent. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 100));

/** A reply an earlier run of the app left waiting. */
function keep(reply: Record<string, unknown> = {}): void {
  localStorage.setItem(
    `${HELD}host.t_1.c_1`,
    JSON.stringify({
      clientMessageId: "c_1",
      text: "still to send",
      attachments: [],
      at: "2026-01-01T00:00:00.000Z",
      since: Date.now(),
      daemonMachineId: null,
      machine: "local",
      identity: { target: "paired:key_a", hostKey: null },
      maybeSent: false,
      maybeSentUnkeyed: false,
      status: "waiting",
      ...reply,
    }),
  );
}

/** An earlier build claimed it and sent it, and its copy could not say so. */
async function leftUnmarked(): Promise<void> {
  await openWindow();
  const { mayReplyGo } = await import("./cache/keptWork");
  expect(await mayReplyGo("c_1", true)).toBe("mine");
}

let idb: FakeIndexedDb;

beforeEach(() => {
  localStorage.clear();
  fake.made.length = 0;
  fake.pinned.current = "key_a";
  fake.daemon.deduplicates = true;
  fake.daemon.answer = async () => accepted;
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the computer a waiting reply is for", () => {
  it("is not the one that took its place in the pairing", async () => {
    const page = await openWindow();
    expect(await page.app.sendMessage("t_1", "for the first computer")).toBe("queued");
    // Paired with another computer, which names neither itself nor a journal.
    fake.pinned.current = "key_b";
    page.restart();
    page.connect(null);
    await settled();
    expect(page.sent()).toEqual([]);
    // Nor is it on the new one's thread of the same id, where Retry would take it over.
    expect(page.rows()).toEqual([]);
    // It is offered as the first one's, and not as the new one's.
    expect(page.app.undeliveredReplies("local")).toEqual([]);
    expect(page.app.undeliveredReplies("paired:key_a", "paired:key_a")).toMatchObject([
      { text: "for the first computer" },
    ]);

    // Nor after the app was closed and opened again.
    const later = await openWindow();
    later.connect(null);
    await settled();
    expect(later.sent()).toEqual([]);
    expect(later.rows()).toEqual([]);
    const [kept] = Object.keys(localStorage).filter((key) => key.startsWith(HELD));
    expect(localStorage.getItem(kept ?? "")).toContain("for the first computer");
  });

  it("is still the same one after a restart of the app", async () => {
    const page = await openWindow();
    expect(await page.app.sendMessage("t_1", "for this computer")).toBe("queued");
    const later = await openWindow();
    later.connect("jrn_a");
    await vi.waitFor(() => expect(later.sent()).toEqual(["for this computer"]));
  });

  it("is told by the journal where no pairing is pinned", async () => {
    fake.pinned.current = null;
    keep({ identity: { target: null, hostKey: "journal:jrn_a" } });
    const other = await openWindow();
    other.connect("jrn_b");
    await settled();
    expect(other.sent()).toEqual([]);
    const written = expect.stringContaining("another computer");
    expect(other.rows()).toMatchObject([{ text: "still to send", unsent: true, why: written }]);
    // It says so after a restart as well, and not where its own computer answers again.
    const later = await openWindow();
    expect(later.rows()).toMatchObject([{ unsent: true, why: undefined }]);
    later.connect("jrn_b");
    expect(later.rows()).toMatchObject([{ unsent: true, why: written }]);
    const back = await openWindow();
    back.connect("jrn_a");
    expect(back.rows()).toMatchObject([{ unsent: true, why: undefined }]);
    // The person's own Retry is for the computer they are on.
    other.app.retryUnsentMessage("t_1", other.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(other.sent()).toEqual(["still to send"]));
  });

  it("is named on its row also where the answer was lost before the other one came", async () => {
    fake.pinned.current = null;
    const identity = { target: null, hostKey: "journal:jrn_a" };
    keep({ identity, maybeSent: true, maybeSentUnkeyed: true });
    const other = await openWindow();
    other.connect("jrn_b");
    await settled();
    expect(other.sent()).toEqual([]);
    expect(other.rows()).toMatchObject([
      { unsent: true, uncertain: true, why: expect.stringContaining("another computer") },
    ]);
  });

  it("is named on its row also where storage says only after the hello that there is one", async () => {
    fake.pinned.current = null;
    keep({ identity: { target: null, hostKey: "journal:jrn_a" }, status: "gaveUp" });
    const getItem = Storage.prototype.getItem;
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key.startsWith(HELD)) throw new Error("the disk is busy");
      return getItem.call(this, key);
    });
    const other = await openWindow();
    other.connect("jrn_b");
    await settled();
    expect(other.rows()).toEqual([]);
    busy.mockRestore();
    const why = expect.stringContaining("another computer");
    await vi.waitFor(() => expect(other.rows()).toMatchObject([{ unsent: true, why }]), {
      timeout: 4_000,
    });
  });

  it("is not taken for the same one where the daemon is too old to say which it is", async () => {
    fake.pinned.current = null;
    keep({ identity: { target: null, hostKey: null } });
    const page = await openWindow();
    page.connect(null);
    await settled();
    expect(page.sent()).toEqual([]);
    expect(page.rows()).toMatchObject([
      { unsent: true, uncertain: false, why: expect.stringContaining("Update rein there") },
    ]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });

  it("stays unknown for one that may have arrived, where the daemon is that old", async () => {
    fake.pinned.current = null;
    keep({ identity: { target: null, hostKey: null }, maybeSent: true });
    const page = await openWindow();
    page.connect(null);
    await settled();
    expect(page.sent()).toEqual([]);
    expect(page.rows()).toMatchObject([
      { unsent: true, uncertain: true, why: expect.stringContaining("Update rein there") },
    ]);
  });

  it("is the one in front at the first press of Send again, also where the daemon is that old", async () => {
    fake.pinned.current = null;
    const identity = { target: null, hostKey: null };
    keep({ identity, maybeSent: true, maybeSentUnkeyed: true });
    const page = await openWindow();
    page.connect(null);
    await settled();
    expect(page.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });

  it("is not guessed for a reply an older build kept without it", async () => {
    keep({ identity: undefined });
    const page = await openWindow();
    page.connect("jrn_a");
    await settled();
    expect(page.sent()).toEqual([]);
    expect(page.rows()).toMatchObject([{ text: "still to send", unsent: true, uncertain: false }]);
  });
});

describe("a reply that ran out of time while the browser stored nothing", () => {
  it("does not go by itself after a restart, and goes once on Retry", async () => {
    keep({ since: Date.now() - 119_800 });
    const before = await openWindow();
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    await vi.waitFor(() => expect(before.rows()).toMatchObject([{ unsent: true }]));
    await settled();
    vi.restoreAllMocks();
    // Its copy could not be changed.
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toContain('"status":"waiting"');

    const after = await openWindow();
    after.connect("jrn_a");
    await vi.waitFor(() =>
      expect(after.rows()).toMatchObject([{ unsent: true, uncertain: false }]),
    );
    expect(after.sent()).toEqual([]);
    after.app.retryUnsentMessage("t_1", after.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(after.sent()).toEqual(["still to send"]));
  });
});

describe("a daemon that takes a repeat as a second message", () => {
  beforeEach(() => {
    fake.daemon.deduplicates = false;
  });

  it("gets a waiting reply once, though two windows brought it back", async () => {
    keep();
    // The answer is still on its way when the second window comes to it.
    let answer: (value: unknown) => void = () => undefined;
    fake.daemon.answer = () =>
      new Promise((resolve) => {
        answer = resolve;
      });
    const first = await openWindow();
    const second = await openWindow();
    first.connect("jrn_a");
    second.connect("jrn_a");
    await settled();
    expect([...first.sent(), ...second.sent()]).toEqual(["still to send"]);
    const other = first.sent().length > 0 ? second : first;
    expect(other.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
    answer(accepted);
    await settled();
    expect([...first.sent(), ...second.sent()]).toHaveLength(1);
  });

  it("is not sent to by a window that comes after the other one's answer", async () => {
    keep();
    const first = await openWindow();
    const second = await openWindow();
    first.connect("jrn_a");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    await settled();
    second.connect("jrn_a");
    await settled();
    expect(second.sent()).toEqual([]);
    // It arrived: nothing is left to ask about.
    expect(second.rows()).toEqual([]);
  });

  it("gets nothing again after a crash, though the reply could not be marked as sent", async () => {
    keep();
    await leftUnmarked();
    // The app dies; its stored copy still says that the reply waits.
    vi.restoreAllMocks();
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toContain('"maybeSent":false');
    const after = await openWindow();
    after.connect("jrn_a");
    await settled();
    expect(after.sent()).toEqual([]);
    expect(after.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
  });

  it("counts as having the reply after its update, too", async () => {
    keep();
    await leftUnmarked();
    vi.restoreAllMocks();
    // The app died, and the daemon was updated: it knows repeats from now on,
    // but not what it took before.
    fake.daemon.deduplicates = true;
    const after = await openWindow();
    after.connect("jrn_a");
    await settled();
    expect(after.sent()).toEqual([]);
    expect(after.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
  });

  it("counts as having it also after a sign-out in another window", async () => {
    keep();
    await leftUnmarked();
    vi.restoreAllMocks();
    await openWindow();
    const { forgetSavedThreads } = await import("./cache/instance");
    await forgetSavedThreads();
    // The reply stays on the device, and says that it never left.
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toContain('"maybeSent":false');
    fake.daemon.deduplicates = true;
    const after = await openWindow();
    after.connect("jrn_a");
    await settled();
    expect(after.sent()).toEqual([]);
    expect(after.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
  });

  it("gets a reply once that one window sends again by hand while another still waits", async () => {
    fake.daemon.answer = () => new Promise(() => undefined);
    // The first window gave up on it; the second one brought it back to send it.
    keep({ status: "gaveUp" });
    const first = await openWindow();
    keep();
    const second = await openWindow();
    first.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toEqual(["still to send"]));
    second.connect("jrn_a");
    await settled();
    expect(second.sent()).toEqual([]);
    expect(second.rows()).toMatchObject([{ unsent: true, uncertain: true }]);
  });

  it("gets it once also where only the stored copy can say so", async () => {
    vi.stubGlobal("indexedDB", undefined);
    fake.daemon.answer = () => new Promise(() => undefined);
    keep({ status: "gaveUp" });
    const first = await openWindow();
    const second = await openWindow();
    for (const page of [first, second]) page.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    second.app.retryUnsentMessage("t_1", second.rows()[0]?.id ?? "");
    await settled();
    expect(second.sent()).toEqual([]);
  });

  it("is not sent to while the stored copy cannot be read, also not by hand", async () => {
    vi.stubGlobal("indexedDB", undefined);
    fake.daemon.answer = () => new Promise(() => undefined);
    keep({ status: "gaveUp" });
    const first = await openWindow();
    const second = await openWindow();
    for (const page of [first, second]) page.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    const getItem = Storage.prototype.getItem;
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key.startsWith(HELD)) throw new Error("the disk is busy");
      return getItem.call(this, key);
    });
    second.app.retryUnsentMessage("t_1", second.rows()[0]?.id ?? "");
    await settled();
    expect(second.sent()).toEqual([]);
    busy.mockRestore();
    // What the first window noted there is still there, and decides.
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toContain('"maybeSentUnkeyed":true');
    await vi.waitFor(
      () => expect(second.rows()).toMatchObject([{ unsent: true, uncertain: true }]),
      { timeout: 4_000 },
    );
    expect(second.sent()).toEqual([]);
  });

  it("gets nothing by itself after a restart when a reply stopped while its copy could not be read", async () => {
    keep();
    const page = await openWindow();
    await settled();
    const getItem = Storage.prototype.getItem;
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key.startsWith(HELD)) throw new Error("the disk is busy");
      return getItem.call(this, key);
    });
    // Its time is up by when the computer answers.
    const later = Date.now() + page.app.OUTBOX_GIVE_UP_MS + 60_000;
    const clock = vi.spyOn(Date, "now").mockReturnValue(later);
    page.connect("jrn_a");
    await vi.waitFor(() => expect(page.rows()).toMatchObject([{ unsent: true }]));
    clock.mockRestore();
    busy.mockRestore();
    expect(page.sent()).toEqual([]);
    const copy = JSON.parse(localStorage.getItem(`${HELD}host.t_1.c_1`) ?? "{}");
    expect(copy).toMatchObject({ status: "gaveUp", maybeSent: true });

    const next = await openWindow();
    next.connect("jrn_a");
    await settled();
    expect(next.rows()).toMatchObject([{ unsent: true }]);
    expect(next.sent()).toEqual([]);
  });

  it("gets no reply by itself whose copy would still say that it never left", async () => {
    keep();
    const page = await openWindow();
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    page.connect("jrn_a");
    // An older build reads nothing but that copy, and would send it again.
    await vi.waitFor(() =>
      expect(page.rows()).toMatchObject([{ unsent: true, why: expect.stringContaining("store") }]),
    );
    expect(page.sent()).toEqual([]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });

  it("gets no reply by itself that an older build's list would still send, and gets it on Retry", async () => {
    keep();
    const list = `${HELD}host.t_1`;
    localStorage.setItem(list, `[${localStorage.getItem(`${list}.c_1`)}]`);
    const page = await openWindow();
    const setItem = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      if (key === list) throw new DOMException("full", "QuotaExceededError");
      setItem.call(this, key, value);
    });
    page.connect("jrn_a");
    // It never left, and its own copy says so again.
    await vi.waitFor(() => expect(page.rows()).toMatchObject([{ unsent: true, uncertain: false }]));
    expect(page.sent()).toEqual([]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });

  it("gets no reply by itself while an older build's list cannot be read, and gets it on Retry", async () => {
    keep();
    const page = await openWindow();
    const getItem = Storage.prototype.getItem;
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key === `${HELD}host.t_1`) throw new Error("the disk is busy");
      return getItem.call(this, key);
    });
    page.connect("jrn_a");
    await vi.waitFor(() =>
      expect(page.rows()).toMatchObject([
        { unsent: true, uncertain: false, why: expect.stringContaining("store") },
      ]),
    );
    expect(page.sent()).toEqual([]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });

  it("gets a reply whose copy could be marked in a storage that is full", async () => {
    keep();
    fake.daemon.answer = () => new Promise(() => undefined);
    const page = await openWindow();
    const setItem = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      if (value.length > (this.getItem(key)?.length ?? 0)) {
        throw new DOMException("full", "QuotaExceededError");
      }
      setItem.call(this, key, value);
    });
    page.connect("jrn_a");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toContain('"maybeSentUnkeyed":true');
  });

  it("does not get a reply that another window's Retry settled while this one could not read it", async () => {
    vi.stubGlobal("indexedDB", undefined);
    let answer: (value: unknown) => void = () => undefined;
    fake.daemon.answer = () =>
      new Promise((resolve) => {
        answer = resolve;
      });
    keep({ status: "gaveUp" });
    const first = await openWindow();
    const second = await openWindow();
    for (const page of [first, second]) page.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    const getItem = Storage.prototype.getItem;
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key.startsWith(HELD)) throw new Error("the disk is busy");
      return getItem.call(this, key);
    });
    second.app.retryUnsentMessage("t_1", second.rows()[0]?.id ?? "");
    await settled();
    // The first one's answer comes, and its copy goes.
    answer(accepted);
    localStorage.removeItem(`${HELD}host.t_1.c_1`);
    busy.mockRestore();
    await vi.waitFor(() => expect(second.rows()).toEqual([]), { timeout: 4_000 });
    expect(second.sent()).toEqual([]);
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`) ?? "").not.toContain("still to send");
  });

  it("gets nothing by a Retry in a window that did not hear that another one's went", async () => {
    keep({ status: "gaveUp" });
    const first = await openWindow();
    const second = await openWindow();
    for (const page of [first, second]) page.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    await settled();
    // Its answer is there, and the copy is gone. The second window still shows the row.
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).toBeNull();
    expect(second.rows()).toMatchObject([{ unsent: true }]);
    second.app.retryUnsentMessage("t_1", second.rows()[0]?.id ?? "");
    await settled();
    expect(second.sent()).toEqual([]);
    expect(second.rows()).toEqual([]);
  });

  it("gets nothing by such a Retry without a database either, but a discarded reply again", async () => {
    vi.stubGlobal("indexedDB", undefined);
    keep({ status: "gaveUp" });
    const first = await openWindow();
    const second = await openWindow();
    const third = await openWindow();
    for (const page of [first, second, third]) page.connect("jrn_a");
    first.app.retryUnsentMessage("t_1", first.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(first.sent()).toHaveLength(1));
    await settled();
    // One window that did not hear of it discards its row, and another asks again.
    third.app.discardUnsentMessage("t_1", third.rows()[0]?.id ?? "");
    second.app.retryUnsentMessage("t_1", second.rows()[0]?.id ?? "");
    await settled();
    expect(second.sent()).toEqual([]);
    expect(second.rows()).toEqual([]);
    // The words are not kept for that, and nothing comes back at the next start.
    expect(localStorage.getItem(`${HELD}host.t_1.c_1`)).not.toContain("still to send");
    expect((await openWindow()).rows()).toEqual([]);
  });

  it("gets a reply that only this window has, though no storage takes anything", async () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    const page = await openWindow();
    // The database is there, and refuses as well.
    await vi.waitFor(() => expect(idb.rows("rein-kept-work", "workIndex")).toBeDefined());
    idb.failWrites("rein-kept-work", "workIndex");
    expect(await page.app.sendMessage("t_1", "only here")).toBe("queued");
    page.connect("jrn_a");
    await vi.waitFor(() => expect(page.sent()).toEqual(["only here"]));
  });

  it("gets nothing by itself where no claim can be stored, and the person's Retry is sent", async () => {
    keep();
    vi.stubGlobal("indexedDB", undefined);
    const page = await openWindow();
    page.connect("jrn_a");
    await settled();
    expect(page.sent()).toEqual([]);
    expect(page.rows()).toMatchObject([{ unsent: true, uncertain: false }]);
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });
});

describe("the list of waiting replies", () => {
  it("is the same one until something in it changes, as each change of the state asks for it", async () => {
    keep();
    const { app } = await openWindow();
    const offered = app.undeliveredReplies("local");
    expect(offered).toMatchObject([{ text: "still to send" }]);
    expect(app.undeliveredReplies("local")).toBe(offered);
    expect(app.undeliveredReplies("machine:other")).toBe(app.undeliveredReplies("machine:other"));
    app.discardUndeliveredReply("local", offered[0]?.id ?? "");
    expect(app.undeliveredReplies("local")).toEqual([]);
  });
});

describe("a waiting reply that was discarded in another window", () => {
  it.each([
    ["a newer daemon", true],
    ["an older daemon", false],
  ])("is not sent to %s, and does not come back", async (_which, deduplicates) => {
    fake.daemon.deduplicates = deduplicates;
    keep();
    const first = await openWindow();
    const second = await openWindow();
    const [reply] = first.app.undeliveredReplies("local");
    first.app.discardUndeliveredReply("local", reply?.id ?? "");
    second.connect("jrn_a");
    await settled();
    expect(second.sent()).toEqual([]);
    expect(second.rows()).toEqual([]);
    expect(Object.keys(localStorage).filter((key) => key.startsWith(HELD))).toEqual([]);
  });

  it.each([
    ["a newer daemon", true],
    ["an older daemon", false],
  ])(
    "is not sent to %s either where that window stored it again at that moment",
    async (_which, deduplicates) => {
      fake.daemon.deduplicates = deduplicates;
      keep();
      const first = await openWindow();
      const second = await openWindow();
      const [reply] = first.app.undeliveredReplies("local");
      first.app.discardUndeliveredReply("local", reply?.id ?? "");
      // The second one had looked just before, and writes its own copy just after.
      keep();
      second.connect("jrn_a");
      await settled();
      expect(second.sent()).toEqual([]);
      expect(second.rows()).toEqual([]);
      expect(Object.keys(localStorage).filter((key) => key.startsWith(HELD))).toEqual([]);
    },
  );

  it("does not come back when the computer refuses it after all", async () => {
    keep();
    let refuse: (error: unknown) => void = () => undefined;
    fake.daemon.answer = () =>
      new Promise((_resolve, reject) => {
        refuse = reject;
      });
    const page = await openWindow();
    page.connect("jrn_a");
    await vi.waitFor(() => expect(page.sent()).toHaveLength(1));
    page.app.discardUndeliveredReply("local", page.rows()[0]?.id ?? "");
    const { ReinRequestError } = await import("@/lib/client/errors");
    refuse(
      new ReinRequestError({ code: "invalid_request", message: "no", retryable: false } as never),
    );
    await settled();
    expect(page.rows()).toEqual([]);
    expect(Object.keys(localStorage).filter((key) => key.startsWith(HELD))).toEqual([]);
  });

  it("leaves the other window at once", async () => {
    keep();
    const page = await openWindow();
    expect(page.rows()).toHaveLength(1);
    const key = `${HELD}host.t_1.c_1`;
    localStorage.removeItem(key);
    window.dispatchEvent(new StorageEvent("storage", { key }));
    expect(page.rows()).toEqual([]);
  });

  it("is sent when the person asks for it again", async () => {
    keep({ status: "gaveUp" });
    const page = await openWindow();
    page.connect("jrn_a");
    localStorage.clear();
    page.app.retryUnsentMessage("t_1", page.rows()[0]?.id ?? "");
    await vi.waitFor(() => expect(page.sent()).toEqual(["still to send"]));
  });
});
