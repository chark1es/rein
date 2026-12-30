// @vitest-environment jsdom
/**
 * The first start after an update that keeps unsent words by their computer
 * (ADR-323), with the real stores over a real storage: what an older build left, a
 * box that opens too early, typing in it, a storage that refuses, and a restart.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fakeIndexedDb } from "@/test/indexedDb";

type Listener = (value: unknown) => void;

const fake = vi.hoisted(() => {
  const made: { status: Listener[]; ready: Listener[] }[] = [];
  const makeClient = () => {
    const listeners = { status: [] as Listener[], ready: [] as Listener[] };
    made.push(listeners);
    const none = () => () => undefined;
    return {
      request: async (body: { type: string }) =>
        body.type === "list_threads" ? { type: "threads", threads: [] } : { type: "ack" },
      onStatus: (listener: Listener) => {
        listeners.status.push(listener);
        return () => undefined;
      },
      onReady: (listener: Listener) => {
        listeners.ready.push(listener);
        return () => undefined;
      },
      onEvent: none,
      onBinary: none,
      onHostUpdateAvailable: none,
      onHostLoad: none,
      onThreadGroupsChanged: none,
      onMachineAppearance: none,
      start: () => undefined,
      stop: () => undefined,
      seedCursor: () => undefined,
      followThreads: () => undefined,
      cursor: () => ({ journalId: null, seq: 0 }),
      clientMessageIds: true,
      goesOnFrom: () => true,
      threadWatch: false,
      threadTail: false,
    };
  };
  return { made, makeClient };
});

vi.mock("@/lib/client/config", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/client/config")>()),
  createClientFromEnv: fake.makeClient,
  readBootConfig: vi.fn(() => ({
    remote: false,
    secure: true,
    localSecure: true,
    mock: false,
    pairing: null,
    connectUrl: null,
    wslPrimary: null,
  })),
}));
vi.mock("@/lib/client/secure", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/client/secure")>()),
  pinnedDaemonKey: () => "key_a",
}));
vi.mock("@/lib/platform/phoneStart", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/phoneStart")>()),
  needsComputer: () => false,
}));

const HOST = "host_studio";
const FOLDER = "~/code";
const OWN = `${HOST}@@paired:key_a`;
const file = {
  id: "f".repeat(64),
  name: "plan.png",
  mime: "image/png",
  size: 4,
  local_path: "",
};
const chip = { kind: "thread" as const, threadId: "t_9", host: "h", title: "before" };

/** A run of the app: its own copy of the modules over the storage they all share. */
async function openApp() {
  vi.resetModules();
  const app = await import("@/lib/store/appStore");
  const { remoteStore } = await import("@/features/remote/remoteStore");
  const kept = await import("./keptHost");
  const { drafts } = await import("./drafts");
  const slots = await import("@/features/drafts/slot");
  const { NewThreadDraftSession } = await import("./newThreadDraft");
  const { keptComputers, sweepKeptComputers } = await import("@/lib/store/keptComputers");
  const old = await import("./oldHosts");
  app.startConnection();
  const own = fake.made.at(-1);
  return {
    kept,
    drafts,
    slots,
    keptComputers,
    sweepKeptComputers,
    unsure: () => old.unsureHosts().map(({ host }) => host),
    start: old.start,
    /** The daemon answers, with the journal it has by now. */
    connect(journalId: string) {
      const online = { status: "online", attempt: 0, transport: "mock", lastConnectedAt: 1 };
      for (const listener of own?.status ?? []) listener({ ...online, error: null });
      for (const listener of own?.ready ?? []) {
        listener({
          reconnected: false,
          hosts: [],
          localHostId: HOST,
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
    /** Its saved list is on screen, and nothing answers. */
    showSaved() {
      const host = { host_id: HOST, name: "studio", online: true };
      app.store.setState({
        ...app.getState(),
        localHostId: HOST,
        hosts: { [HOST]: host } as never,
      });
    },
    /** The account says which computers it has: none beside the paired one. */
    list(at = 1) {
      remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in", lastSyncAt: at });
    },
    /** The new-thread box, open on the computer in front. */
    openBox() {
      const session = new NewThreadDraftSession(drafts, {
        workspace: FOLDER,
        slotHost: kept.newThreadHost,
        takeOld: (host, folder) => slots.takeOldDraft(slots.newThreadSlot(host, folder)),
      });
      const { slotHost = HOST } = session.adoptHost(HOST);
      const slot = slots.newThreadSlot(slotHost, FOLDER);
      slots.openSlot(slot);
      return { session, slot, slotHost, holds: () => slots.readSlot(slot).draft };
    },
  };
}
type App = Awaited<ReturnType<typeof openApp>>;

/** The storage keys of what is kept by host, and under which host. */
const hosts = (app: App) => [...new Set(app.kept.keptEntries().map(({ host }) => host))].sort();
/** Longer than a draft waits to be written. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 450));

/** What an older build left: words, a file and a chip for one task. */
async function leaveOldDraft(): Promise<void> {
  const older = await openApp();
  older.slots.putDraft(older.slots.newThreadSlot(HOST, FOLDER), {
    text: "old words",
    attachments: [file],
    references: [chip],
  });
  older.drafts.flush();
}
const oldDraft = { text: "old words", attachments: [file], references: [chip] };

let refuses: (method: "setItem" | "removeItem", key: string) => boolean = () => false;

beforeEach(async () => {
  localStorage.clear();
  fake.made.length = 0;
  vi.stubGlobal("indexedDB", fakeIndexedDb().factory);
  await leaveOldDraft();
  for (const method of ["setItem", "removeItem"] as const) {
    const real = Storage.prototype[method];
    vi.spyOn(Storage.prototype, method).mockImplementation(function (
      this: Storage,
      ...args: string[]
    ) {
      if (refuses(method, args[0] ?? "")) throw new DOMException("full", "QuotaExceededError");
      Reflect.apply(real, this, args);
    });
  }
});
afterEach(() => {
  refuses = () => false;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the first start after the update (ADR-323)", () => {
  it("brings an old draft into the box that opens, with its files and chips, and keeps it", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    app.list();
    const box = app.openBox();
    expect(box.slotHost).toBe(OWN);
    expect(box.session.snapshot().text).toBe("old words");
    expect(box.holds()).toMatchObject(oldDraft);
    expect(hosts(app)).toEqual([OWN]);

    const later = await openApp();
    later.connect("jrn_a");
    expect(later.openBox().holds()).toMatchObject(oldDraft);
  });

  it("leaves a box alone that opened before the list, until it is opened again", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    const box = app.openBox();
    app.list();
    await settled();
    expect(box.holds()).toMatchObject({ text: "", attachments: [], references: [] });
    // It has a name in the list of what was not sent.
    expect(app.unsure()).toEqual([HOST]);
    expect(box.session.commitWorkspace(FOLDER).text).toBe("old words");
    expect(box.holds()).toMatchObject(oldDraft);
    expect(app.unsure()).toEqual([]);
  });

  it("keeps both what was typed there and the old draft, which stays offered", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    const box = app.openBox();
    box.session.setText("typed just now");
    app.list();
    // Not stored yet.
    expect(box.session.commitWorkspace(FOLDER).text).toBe("typed just now");
    await settled();
    expect(hosts(app)).toEqual([HOST, OWN]);
    expect(app.unsure()).toEqual([HOST]);

    const later = await openApp();
    later.connect("jrn_a");
    later.start();
    later.list();
    const again = later.openBox();
    expect(again.holds()).toMatchObject({
      text: "typed just now",
      attachments: [],
      references: [],
    });
    // Sent. The old one comes to the next empty box, whole.
    later.slots.takeSent(again.slot, later.slots.readSlot(again.slot)).receipt.safe();
    expect(later.openBox().holds()).toMatchObject(oldDraft);
  });

  it("takes over a file for an empty box, and none for one that has words", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    const old = app.slots.newThreadSlot(HOST, FOLDER);
    app.drafts.slots.clearIfRevision(old, app.drafts.slots.read(old).revision);
    const box = app.openBox();
    box.session.setText("typed just now");
    app.list();
    box.session.commitWorkspace(FOLDER);
    expect(box.holds()).toMatchObject({ text: "typed just now", attachments: [] });
  });

  it("does it again when the app died between the copies and the removal", async () => {
    refuses = (method, key) => method === "removeItem" && key.includes(HOST);
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    app.list();
    expect(app.openBox().holds()).toMatchObject(oldDraft);
    expect(hosts(app)).toEqual([HOST, OWN]);
    refuses = () => false;

    const later = await openApp();
    later.connect("jrn_a");
    later.start();
    later.list();
    const box = later.openBox();
    expect(box.holds()).toMatchObject(oldDraft);
    expect(hosts(later)).toEqual([OWN]);
    later.slots.takeSent(box.slot, later.slots.readSlot(box.slot)).receipt.safe();
    expect(later.openBox().holds().text).toBe("");
  });

  it("leaves all of it where it is, and offered, while storage has no room", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    app.list();
    refuses = (method, key) => method === "setItem" && key.startsWith("rein.composer-refs.");
    expect(app.openBox().holds()).toMatchObject({ text: "", attachments: [], references: [] });
    expect(hosts(app)).toEqual([HOST]);
    expect(app.unsure()).toEqual([HOST]);
    refuses = () => false;
    expect(app.openBox().holds()).toMatchObject(oldDraft);
  });

  it("finds words again that were kept before the computer answered with another journal", async () => {
    const app = await openApp();
    app.showSaved();
    app.start();
    app.list();
    // Nothing answered yet. The pinned key says whose they are, and that is noted.
    expect(app.openBox().holds()).toMatchObject(oldDraft);
    expect(Object.values(app.keptComputers())).toMatchObject([
      { proofs: ["paired:key_a", "key:key_a"] },
    ]);

    const later = await openApp();
    later.connect("jrn_new");
    expect(later.openBox().holds()).toMatchObject(oldDraft);
    expect(Object.keys(later.keptComputers())).toEqual(["paired:key_a"]);
  });

  it("is not a reason to remember a computer that only a folder was chosen for", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    app.start();
    app.list();
    const box = app.openBox();
    box.session.commitWorkspace(FOLDER);
    app.slots.takeSent(box.slot, app.slots.readSlot(box.slot)).receipt.safe();
    const month = 31 * 24 * 60 * 60 * 1000;
    app.sweepKeptComputers(Date.now() + month);
    expect(app.keptComputers()).toEqual({});
    expect(JSON.stringify({ ...localStorage })).not.toContain("key_a");
  });

  it("costs nothing for each letter typed", async () => {
    const app = await openApp();
    app.connect("jrn_a");
    const box = app.openBox();
    app.drafts.writeThreadDraft(HOST, "t_1", "a");
    const config = vi.mocked((await import("@/lib/client/config")).readBootConfig);
    config.mockClear();
    const reads = vi.spyOn(Storage.prototype, "getItem");
    for (let count = 0; count < 20; count += 1) {
      box.session.setText("x".repeat(count + 1));
      // What the view asks as it renders.
      app.kept.newThreadHost(HOST);
      app.drafts.writeThreadDraft(HOST, "t_1", "y".repeat(count + 1));
    }
    expect(config).not.toHaveBeenCalled();
    expect(reads.mock.calls.filter(([key]) => key === "rein.kept.computers")).toEqual([]);
  });
});
