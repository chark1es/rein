import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Share, ShareInboxBridge } from "@/lib/platform/shareInbox";

const world = vi.hoisted(() => ({
  online: true,
  demo: false,
  client: { name: "client-a" },
  ui: { newThreadOpen: false, newThreadPreset: null as object | null },
  listeners: new Set<() => void>(),
  openNewThread: vi.fn(),
  pushToast: vi.fn(),
  dismissToast: vi.fn(),
  /** Lets a tray item count as stored, by its key. */
  keep: new Map<string, () => void>(),
  room: 10,
}));

const tray = vi.hoisted(() => ({
  addAttachmentFiles: vi.fn((_tray: string, files: readonly File[], _client: unknown) =>
    files.slice(0, world.room).map((file) => file.name),
  ),
  whenAttachmentKept: vi.fn(
    (key: string) =>
      new Promise<void>((resolve) => {
        world.keep.set(key, resolve);
      }),
  ),
  /** Answers the wait for the uploads of a share whose draft is gone. */
  upload: (_done: boolean): void => undefined,
  prepareSubmission: vi.fn(
    (_tray: string, _signal: AbortSignal, _client: unknown) =>
      new Promise((resolve) => {
        tray.upload = (done) =>
          resolve(done ? { keys: ["shot.png"], attachments: [{ id: "blob" }] } : null);
      }),
  ),
  takeFiles: vi.fn(() => ({ unpack: vi.fn(), safe: vi.fn() })),
  clearAttachmentDrafts: vi.fn(),
}));
const slots = vi.hoisted(() => ({
  addWords: vi.fn(),
  keepApart: vi.fn(),
  /** Another draft is in the slot by now. */
  moves: 0,
  slotMoves: () => slots.moves,
  asLoaded: true,
  isAsLoaded: () => slots.asLoaded,
}));

vi.mock("@/lib/store/appStore", () => ({
  frontMachine: () => "mac-a",
  getClient: () => world.client,
  clientFor: () => world.client,
  sliceFor: () => undefined,
  connectedMachines: () => [],
  getState: () => ({ ui: world.ui }),
  store: {
    subscribe: (listener: () => void) => {
      world.listeners.add(listener);
      return () => world.listeners.delete(listener);
    },
  },
  openNewThread: world.openNewThread,
}));
vi.mock("@/lib/toast", () => ({ pushToast: world.pushToast, dismissToast: world.dismissToast }));
vi.mock("@/features/attachments/use-attachments", () => tray);
vi.mock("@/features/drafts/slot", () => slots);
vi.mock("@/features/demo/demoMode", () => ({ isDemoMode: () => world.demo }));
vi.mock("@/features/newThread/startableHosts", () => ({
  startableHosts: () => (world.online ? ["host-a"] : []),
}));

const { chooserOpened, reportChooser } = await import("@/features/newThread/chooserOutcome");
const { registerCaptureSlot, resetCaptureSlots } = await import("@/features/capture/target");

const { ASK_AGAIN_MS, CONNECT_QUIET_MS, receiveShares, resetShareFlow } = await import("./flow");
/** Lets the draft that took the words count as stored. */
let storeDraft: () => void = () => undefined;
const addText = vi.fn(
  (_text: string) =>
    new Promise<void>((resolve) => {
      storeDraft = resolve;
    }),
);
const SITE = { scope: "new-thread" as const, host: "host-a", target: "~/site" };
const SHOT = { key: 0, name: "shot.png", mime: "image/png", size: 3 };
const LOG = { key: 1, name: "build.log", mime: "text/plain", size: 3 };

function share(patch: Partial<Share> = {}): Share {
  return { id: "s1", text: null, files: [], leftOut: 0, ...patch };
}

function inbox(shares: Share[], refused = 0) {
  return {
    pending: vi.fn(async () => ({ shares, refused })),
    read: vi.fn(async (_share, file) => new File(["abc"], file.name, { type: file.mime })),
    wordsDone: vi.fn(async () => undefined),
    fileDone: vi.fn(async () => undefined),
    discard: vi.fn(async () => undefined),
  } satisfies ShareInboxBridge;
}

function changed(): void {
  for (const listener of [...world.listeners]) listener();
}

/** The person picks a project in the open chooser; its draft shows and takes files. */
function pick(): void {
  const selection = { host: "host-a", workspace: "~/site" };
  Object.assign(world.ui, { newThreadOpen: true, newThreadPreset: selection });
  reportChooser({ kind: "picked", selection });
  registerCaptureSlot({
    trayKey: "tray-site",
    host: "host-a",
    enabled: true,
    reason: null,
    selection,
    ready: true,
    draft: SITE,
  });
}

const settled = () => vi.advanceTimersByTimeAsync(0);
const titles = () => world.pushToast.mock.calls.map(([toast]) => toast.title);

beforeEach(() => {
  vi.useFakeTimers();
  Object.assign(world, { online: true, demo: false, room: 10 });
  slots.asLoaded = true;
  Object.assign(world.ui, { newThreadOpen: false, newThreadPreset: null });
  world.listeners.clear();
  world.keep.clear();
  world.openNewThread.mockImplementation(() => chooserOpened());
  slots.addWords.mockImplementation((_draft: unknown, text: string) => addText(text));
  resetShareFlow();
});

afterEach(() => {
  resetCaptureSlots();
  vi.clearAllMocks();
  vi.useRealTimers();
});

describe("a share from another app", () => {
  it("puts words and files in the picked draft, and lets go of a file once the tray stored it", async () => {
    const bridge = inbox([share({ text: "https://x.dev", files: [SHOT, LOG] })]);
    const done = receiveShares(bridge);
    await settled();
    expect(world.openNewThread).toHaveBeenCalledOnce();
    // Nothing is placed, or given up by the shell, before the person picks.
    expect(addText).not.toHaveBeenCalled();
    expect(bridge.wordsDone).not.toHaveBeenCalled();

    pick();
    await done;
    expect(addText).toHaveBeenCalledExactlyOnceWith("https://x.dev");
    // On screen is not stored: the shell still has the only copy that lasts.
    expect(bridge.wordsDone).not.toHaveBeenCalled();
    storeDraft();
    await settled();
    expect(bridge.wordsDone).toHaveBeenCalledOnce();
    const [trayKey, files, client] = tray.addAttachmentFiles.mock.calls[0] ?? [];
    expect([trayKey, client]).toEqual(["tray-site", world.client]);
    expect(files?.map((file) => file.name)).toEqual(["shot.png", "build.log"]);
    expect(bridge.fileDone).not.toHaveBeenCalled();

    world.keep.get("build.log")?.();
    await settled();
    expect(bridge.fileDone).toHaveBeenCalledExactlyOnceWith(expect.anything(), LOG);
    expect(bridge.discard).not.toHaveBeenCalled();
  });

  it("keeps the shell's copy of the words while the draft is not stored, until the next start", async () => {
    const bridge = inbox([share({ text: "a note" }), share({ id: "s2", files: [SHOT] })]);
    const done = receiveShares(bridge);
    await settled();
    pick();
    await settled();
    expect(addText).toHaveBeenCalledExactlyOnceWith("a note");
    expect(bridge.wordsDone).not.toHaveBeenCalledWith(expect.objectContaining({ id: "s1" }));
    // It holds up no other share.
    expect(world.openNewThread).toHaveBeenCalledTimes(2);
    reportChooser({ kind: "dismissed" });
    await vi.advanceTimersByTimeAsync(ASK_AGAIN_MS);
    await done;

    // Killed before the draft was stored: a cold start offers the words again.
    resetShareFlow();
    resetCaptureSlots();
    world.openNewThread.mockClear();
    const again = receiveShares(bridge);
    await settled();
    expect(world.openNewThread).toHaveBeenCalledOnce();
    pick();
    await settled();
    storeDraft();
    await settled();
    expect(bridge.wordsDone).toHaveBeenCalledWith(expect.objectContaining({ id: "s1" }));
    reportChooser({ kind: "dismissed" });
    await vi.advanceTimersByTimeAsync(ASK_AGAIN_MS);
    await again;
  });

  describe("whose files are still being read when the project is picked", () => {
    let read: () => void = () => undefined;
    const slow = () => {
      const bridge = inbox([share({ text: "a note", files: [SHOT] })]);
      bridge.read.mockImplementation(
        (_share, file) =>
          new Promise((resolve) => {
            read = () => resolve(new File(["abc"], file.name, { type: file.mime }));
          }),
      );
      return bridge;
    };

    it("shows nothing of it before all of it is there", async () => {
      const done = receiveShares(slow());
      await settled();
      pick();
      await settled();
      expect(addText).not.toHaveBeenCalled();
      expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
      read();
      await done;
      expect(slots.addWords).toHaveBeenCalledExactlyOnceWith(SITE, "a note");
      expect(tray.addAttachmentFiles).toHaveBeenCalledOnce();
    });

    it("goes whole to the stash once another draft took the place of the one there", async () => {
      const bridge = slow();
      const done = receiveShares(bridge);
      await settled();
      pick();
      await settled();
      slots.moves += 1;
      const bound = world.client;
      world.client = { name: "client-b" };
      read();
      await done;
      world.client = bound;
      // On the computer that was picked, whichever is in front by now.
      expect(tray.prepareSubmission.mock.calls[0]?.[2]).toBe(bound);
      expect(addText).not.toHaveBeenCalled();
      expect(tray.addAttachmentFiles.mock.calls.map(([key]) => key)).not.toContain("tray-site");
      expect(slots.keepApart).not.toHaveBeenCalled();
      tray.upload(true);
      await settled();
      expect(slots.keepApart).toHaveBeenCalledExactlyOnceWith(
        SITE,
        expect.objectContaining({ text: "a note", attachments: [{ id: "blob" }] }),
        "What you shared is in the stash of the project you picked",
      );
      // The shell lets go once the stash is stored, as with a refused start.
      expect(bridge.wordsDone).not.toHaveBeenCalled();
      expect(bridge.fileDone).not.toHaveBeenCalled();
    });

    it("stays with the shell when its files cannot be uploaded for the stash", async () => {
      const bridge = slow();
      const done = receiveShares(bridge);
      await settled();
      pick();
      await settled();
      slots.moves += 1;
      read();
      await done;
      tray.upload(false);
      await settled();
      expect(slots.keepApart).not.toHaveBeenCalled();
      expect(titles()).toContain("What you shared was not added");
      expect(bridge.wordsDone).not.toHaveBeenCalled();
      expect(bridge.fileDone).not.toHaveBeenCalled();
      expect(bridge.discard).not.toHaveBeenCalled();
    });

    it("says where it is when the person has left that draft", async () => {
      const done = receiveShares(slow());
      await settled();
      pick();
      await settled();
      resetCaptureSlots();
      read();
      await done;
      expect(slots.addWords).toHaveBeenCalledExactlyOnceWith(SITE, "a note");
      expect(titles()).toContain("What you shared is in the draft of the project you picked");
    });
  });

  it("acknowledges a long note by its file alone, wherever it goes", async () => {
    const bridge = inbox([share({ text: "x".repeat(5000) })]);
    const done = receiveShares(bridge);
    await settled();
    pick();
    slots.asLoaded = false;
    await done;
    tray.upload(true);
    await settled();
    const { receipt } = slots.keepApart.mock.calls[0]?.[1] ?? {};
    receipt.words();
    receipt.safe();
    await settled();
    expect(bridge.wordsDone).not.toHaveBeenCalled();
    const [name] = tray.addAttachmentFiles.mock.calls[0]?.[1].map((file) => file.name) ?? [];
    world.keep.get(name ?? "")?.();
    await settled();
    expect(bridge.wordsDone).toHaveBeenCalledOnce();
  });

  it("places nothing when no file of it could be read", async () => {
    const bridge = inbox([share({ files: [SHOT] })]);
    bridge.read.mockRejectedValue(new Error("gone"));
    const done = receiveShares(bridge);
    await settled();
    pick();
    slots.asLoaded = false;
    await done;
    await settled();
    expect(titles()).toContain("1 shared item was not added");
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(slots.keepApart).not.toHaveBeenCalled();
  });

  it("is asked about once, though the shell lists it until its files are stored", async () => {
    const bridge = inbox([share({ files: [SHOT] })]);
    const done = receiveShares(bridge);
    await settled();
    pick();
    await done;
    await receiveShares(bridge);
    expect(world.openNewThread).toHaveBeenCalledOnce();
  });

  it("goes in as a file when the words are long, ahead of the files", async () => {
    world.room = 1;
    const bridge = inbox([share({ text: "x".repeat(5000), files: [SHOT] })]);
    const done = receiveShares(bridge);
    await settled();
    pick();
    await done;
    await settled();
    expect(addText).not.toHaveBeenCalled();
    const files = tray.addAttachmentFiles.mock.calls[0]?.[1] ?? [];
    expect(files.map((file) => file.type)).toEqual(["text/plain", "image/png"]);
    // The tray had no room for the picture and said so; the words are not stored yet.
    expect(bridge.fileDone).toHaveBeenCalledOnce();
    expect(bridge.wordsDone).not.toHaveBeenCalled();
    world.keep.get(files[0]?.name ?? "")?.();
    await settled();
    expect(bridge.wordsDone).toHaveBeenCalledOnce();
  });

  it("is dropped only after a closed chooser could be opened again", async () => {
    const bridge = inbox([share({ text: "hi" })]);
    const done = receiveShares(bridge);
    await settled();
    reportChooser({ kind: "dismissed" });
    await settled();
    expect(bridge.discard).not.toHaveBeenCalled();
    world.pushToast.mock.calls.at(-1)?.[0].action.onClick();
    await settled();
    expect(world.openNewThread).toHaveBeenCalledTimes(2);
    reportChooser({ kind: "dismissed" });
    await vi.advanceTimersByTimeAsync(ASK_AGAIN_MS);
    await done;
    expect(bridge.discard).toHaveBeenCalledOnce();
    expect(addText).not.toHaveBeenCalled();
  });

  it("waits for a computer, and says so when that takes a while", async () => {
    world.online = false;
    const bridge = inbox([share({ text: "hi" })]);
    void receiveShares(bridge);
    await vi.advanceTimersByTimeAsync(CONNECT_QUIET_MS);
    expect(titles()).toEqual(["What you shared is kept"]);
    expect(world.openNewThread).not.toHaveBeenCalled();
    world.online = true;
    changed();
    await settled();
    expect(world.dismissToast).toHaveBeenCalled();
    expect(world.openNewThread).toHaveBeenCalledOnce();
  });

  it("says what was not taken, and asks nothing when nothing was", async () => {
    const bridge = inbox([share({ leftOut: 2 })], 1);
    await receiveShares(bridge);
    expect(titles()).toEqual(["1 shared item was not added", "2 shared items were not added"]);
    expect(bridge.wordsDone).toHaveBeenCalledOnce();
    expect(world.openNewThread).not.toHaveBeenCalled();
  });

  it("counts a file the shell cannot read, and still places the rest", async () => {
    const bridge = inbox([share({ files: [SHOT, LOG] })]);
    bridge.read.mockRejectedValueOnce(new Error("gone"));
    const done = receiveShares(bridge);
    await settled();
    pick();
    await done;
    expect(titles()).toContain("1 shared item was not added");
    expect(tray.addAttachmentFiles.mock.calls[0]?.[1].map((file) => file.name)).toEqual([
      "build.log",
    ]);
  });

  it("stays with the shell in the demo", async () => {
    world.demo = true;
    const bridge = inbox([share({ text: "hi" })]);
    await receiveShares(bridge);
    expect(titles()).toEqual(["What you shared is kept"]);
    expect(world.openNewThread).not.toHaveBeenCalled();
    expect(bridge.discard).not.toHaveBeenCalled();
  });
});
