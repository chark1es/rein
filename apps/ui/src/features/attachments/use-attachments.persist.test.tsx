// @vitest-environment jsdom

import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Attachment, ClientRequest } from "@/gen";
import {
  attachmentStorageKey,
  bytesToBase64,
  MAX_STORED_FILE_BYTES,
  newThreadTrayKey,
  type StoredAttachment,
  threadTrayKey,
} from "./persistence";

type Request = ClientRequest & { type: string };

const daemon = vi.hoisted(() => ({
  requests: [] as { type: string; [key: string]: unknown }[],
  /** Which blob ids the daemon has swept. */
  swept: new Set<string>(),
  /** When set, uploads run to the end and commit under this id. */
  commitAs: null as string | null,
  /** When set, the daemon refuses every upload. */
  refuses: false,
  /** Binary listeners of every module copy's frame router. */
  binary: new Set<(data: ArrayBuffer) => void>(),
  /** How many clients `getClient` handed out, and which one took each request. */
  clients: 0,
  via: [] as { type: string; client: number }[],
}));

vi.mock("./picker", () => ({ pickWithDesktop: () => Promise.resolve([]) }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => {
    daemon.clients += 1;
    return clientNumbered(daemon.clients);
  },
}));

function clientNumbered(number: number) {
  return {
    getSnapshot: () => ({ status: "online" }),
    onStatus: () => () => undefined,
    onBinary: (listener: (data: ArrayBuffer) => void) => {
      daemon.binary.add(listener);
      return () => daemon.binary.delete(listener);
    },
    // Acknowledge every chunk at once: an ack is the chunk's header with the
    // Ack kind (5) and no payload.
    sendBinary: (frame: Uint8Array) => {
      const ack = new Uint8Array(16);
      ack.set(frame.subarray(0, 16));
      ack[3] = 5;
      queueMicrotask(() => {
        for (const listener of daemon.binary) listener(ack.buffer);
      });
    },
    request: (request: Request) => {
      daemon.requests.push(request as { type: string });
      daemon.via.push({ type: request.type, client: number });
      if (daemon.refuses && request.type === "begin_upload") {
        return Promise.reject(new Error("no room"));
      }
      if (daemon.commitAs && request.type === "begin_upload") {
        return Promise.resolve({
          type: "upload_started",
          upload: { upload_id: "up_1", stream_id: 7, chunk_size: 65_536 },
        });
      }
      if (daemon.commitAs && request.type === "commit_upload") {
        return Promise.resolve({
          type: "upload_committed",
          blob: {
            id: daemon.commitAs,
            name: "paste.png",
            mime: "image/png",
            size: 3,
            created_at: "2026-12-05T00:00:00Z",
            has_thumbnail: false,
          },
        });
      }
      if (request.type === "get_blob") {
        const id = (request as { id: string }).id;
        if (daemon.swept.has(id)) {
          // The module copy the hook loaded, so its `instanceof` check holds.
          return import("@/lib/client/errors").then(({ ReinRequestError }) => {
            throw new ReinRequestError({ code: "not_found", message: "gone", hint: null });
          });
        }
        // An empty range: the check needs no bytes to follow.
        return Promise.resolve({
          type: "blob",
          download: {
            id,
            name: "x",
            mime: "image/png",
            size: 0,
            offset: 0,
            stream_id: 1,
            thumbnail: false,
          },
        });
      }
      // Uploads stay in flight: the tests look at what is stored meanwhile.
      return new Promise(() => undefined);
    },
  };
}

type Hook = typeof import("./use-attachments");
let latest: ReturnType<Hook["useAttachmentDrafts"]> | undefined;

/** Reading a file, hashing it and the store's debounce, on a loaded machine. */
const SLOW = { timeout: 5_000 };

const CHECKING = "Checking the attachments are still on the computer…";
const REMOVE_FAILED = "Remove the attachment that could not be attached.";

/** The module copy the current test loaded. */
let hook: Hook;

/** A fresh copy of the module, as a reload would load it. */
async function load(): Promise<Hook> {
  vi.resetModules();
  hook = await import("./use-attachments");
  return hook;
}

function Probe({ tray, enabled = true }: { tray: string; enabled?: boolean }) {
  latest = hook.useAttachmentDrafts(tray, { enabled, disabledReason: enabled ? null : "off" });
  return null;
}

/**
 * A tray of its own per test: a module copy from an earlier test can still
 * finish a debounced write after the next test has started.
 */
let TRAY = threadTrayKey("host_a", "th_0");
let trayCounter = 0;
const ID = "cd".repeat(32);

function storedRef(id = ID): StoredAttachment {
  return {
    name: "shot.png",
    mime: "image/png",
    size: 4,
    blob: { id, name: "shot.png", mime: "image/png", size: 4 },
  };
}

function seed(tray: string, items: StoredAttachment[]): void {
  localStorage.setItem(
    attachmentStorageKey(tray),
    JSON.stringify({ updatedAt: Date.now(), items }),
  );
}

function stored(tray: string): StoredAttachment[] | null {
  const raw = localStorage.getItem(attachmentStorageKey(tray));
  return raw ? (JSON.parse(raw) as { items: StoredAttachment[] }).items : null;
}

function requested(type: string): number {
  return daemon.requests.filter((request) => request.type === type).length;
}

beforeEach(() => {
  trayCounter += 1;
  TRAY = threadTrayKey("host_a", `th_${trayCounter}`);
  localStorage.clear();
  daemon.requests = [];
  daemon.swept.clear();
  daemon.commitAs = null;
  daemon.refuses = false;
  daemon.binary.clear();
  daemon.via = [];
  URL.createObjectURL = vi.fn(() => "blob:preview");
  URL.revokeObjectURL = vi.fn();
});

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  latest = undefined;
});

// Each test loads the module graph afresh, once more for a reload.
describe("composer attachments that outlive the composer", { timeout: 20_000 }, () => {
  it("keeps a pasted image when the composer goes away and comes back", async () => {
    await load();
    const view = render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array([1, 2, 3])], "paste.png", { type: "image/png" })]);
    });
    const key = latest?.tasks[0]?.key;
    view.unmount();

    render(<Probe tray={TRAY} />);
    expect(latest?.tasks.map((task) => task.key)).toEqual([key]);
    expect(latest?.tasks[0]?.previewUrl).toBe("blob:preview");
    // The upload kept running; coming back did not start a second one.
    await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);
  });

  it("stores a small file's bytes while it uploads, so a reload can finish it", async () => {
    await load();
    render(<Probe tray={TRAY} />);
    const bytes = new Uint8Array([9, 8, 7, 6]);
    act(() => {
      latest?.addFiles([new File([bytes], "paste.png", { type: "image/png" })]);
    });
    await waitFor(() => expect(stored(TRAY)?.[0]?.data).toBe(bytesToBase64(bytes)), SLOW);
    // Let this page's upload reach the daemon before the reload counts requests.
    await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);

    // Reload: the tray comes back and its upload runs again from the bytes.
    cleanup();
    daemon.requests = [];
    await load();
    render(<Probe tray={TRAY} />);
    expect(latest?.tasks).toHaveLength(1);
    expect(latest?.tasks[0]?.file.name).toBe("paste.png");
    expect(latest?.tasks[0]?.file.size).toBe(4);
    await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);
  });

  it("says a file is kept once a reload could not lose it", async () => {
    await load();
    const waits: Record<string, boolean> = {};
    const add = (name: string, size: number) => {
      const file = new File([new Uint8Array(size)], name, { type: "text/plain" });
      const [key = ""] = hook.addAttachmentFiles(TRAY, [file], clientNumbered(0) as never);
      waits[name] = false;
      void hook.whenAttachmentKept(key).then(() => {
        waits[name] = true;
      });
      return key;
    };
    // Small: storage has its bytes while the upload runs.
    add("small.txt", 4);
    // Too large for that, and the upload never ends here.
    const large = add("large.txt", 900 * 1024);
    await waitFor(() => expect(waits["small.txt"]).toBe(true), SLOW);
    expect(waits["large.txt"]).toBe(false);
    hook.discardAttachmentDrafts(TRAY, [large]);
    await waitFor(() => expect(waits["large.txt"]).toBe(true), SLOW);

    // Uploaded: its reference is stored.
    daemon.commitAs = ID;
    add("sent.txt", 900 * 1024);
    await waitFor(() => expect(waits["sent.txt"]).toBe(true), SLOW);
    expect(stored(TRAY)?.some((item) => item.blob?.id === ID)).toBe(true);
  });

  it("keeps a source through every start until one is taken, or storage has the file", async () => {
    const hook = await load();
    daemon.commitAs = ID;
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    const settle = () => new Promise((resolve) => setTimeout(resolve));
    const shared = async () => {
      const file = new File([new Uint8Array(4)], "a.txt", { type: "text/plain" });
      const [key = ""] = hook.addAttachmentFiles(TRAY, [file], clientNumbered(0) as never);
      const done = vi.fn();
      void hook.whenAttachmentKept(key).then(done);
      await waitFor(() => expect(hook.readTray(TRAY).attachments).toHaveLength(1), SLOW);
      return { key, done };
    };
    try {
      const { key, done } = await shared();
      // Refused twice: the same item is back, and is waited for as before.
      for (let start = 0; start < 2; start += 1) {
        const files = hook.takeFiles(TRAY, [key]);
        expect(hook.readTray(TRAY).keys).toEqual([]);
        await settle();
        expect(done).not.toHaveBeenCalled();
        files.unpack(TRAY);
        expect(hook.readTray(TRAY).keys).toEqual([key]);
        // It landed: a late answer takes nothing away.
        files.safe();
        await settle();
        expect(done).not.toHaveBeenCalled();
      }
      expect(hook.isTrayStored(TRAY)).toBe(false);
      hook.takeFiles(TRAY, [key]).safe();
      await settle();
      expect(done).toHaveBeenCalledOnce();

      const second = await shared();
      hook.takeFiles(TRAY, [second.key]).unpack(TRAY);
      setItem.mockRestore();
      // The page is about to go, and storage takes it now.
      window.dispatchEvent(new Event("pagehide"));
      expect(stored(TRAY)?.map((item) => item.blob?.id)).toEqual([ID]);
      await waitFor(() => expect(second.done).toHaveBeenCalledOnce(), SLOW);
      hook.discardAttachmentDrafts(TRAY, [second.key]);
    } finally {
      setItem.mockRestore();
    }
  });

  it.each(["replaced", "removed"])(
    "leaves files that another window %s alone when this idle one closes",
    async (how) => {
      seed(TRAY, [{ ...storedRef(), key: "mine" }]);
      const hook = await load();
      expect(hook.readTray(TRAY).keys).toEqual(["mine"]);
      const theirs = { ...storedRef("ef".repeat(32)), key: "theirs" };
      if (how === "replaced") seed(TRAY, [theirs]);
      else localStorage.removeItem(attachmentStorageKey(TRAY));
      const before = localStorage.getItem(attachmentStorageKey(TRAY));
      window.dispatchEvent(new Event("pagehide"));
      expect(localStorage.getItem(attachmentStorageKey(TRAY))).toBe(before);
    },
  );

  it("does not try a refused write again over what another window stored before it", async () => {
    const hook = await load();
    daemon.commitAs = ID;
    hook.readTray(TRAY);
    seed(TRAY, [{ ...storedRef("ef".repeat(32)), key: "theirs" }]);
    const before = localStorage.getItem(attachmentStorageKey(TRAY));
    const refuse = () => {
      throw new DOMException("full", "QuotaExceededError");
    };
    // Refused whole: not even what was there can be cut to what this one has.
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(refuse);
    const removeItem = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(refuse);
    try {
      const file = new File([new Uint8Array(4)], "a.txt", { type: "text/plain" });
      hook.addAttachmentFiles(TRAY, [file], clientNumbered(0) as never);
      await waitFor(() => expect(hook.readTray(TRAY).attachments).toHaveLength(1), SLOW);
      hook.persistNow(TRAY);
    } finally {
      setItem.mockRestore();
      removeItem.mockRestore();
    }
    window.dispatchEvent(new Event("pagehide"));
    expect(localStorage.getItem(attachmentStorageKey(TRAY))).toBe(before);
    hook.discardAttachmentDrafts(TRAY, hook.readTray(TRAY).keys);
  });

  it("checks a file on the computer it is for, and uploads it again only there", async () => {
    const hook = await load();
    daemon.commitAs = ID;
    const bound = clientNumbered(100) as never;
    const file = new File([new Uint8Array(3)], "a.txt", { type: "text/plain" });
    hook.addAttachmentFiles(TRAY, [file], bound);
    await waitFor(() => expect(hook.readTray(TRAY).attachments).toHaveLength(1), SLOW);
    // Another computer is in front by now, and the check is due.
    daemon.swept.add(ID);
    daemon.via = [];
    const now = vi.spyOn(Date, "now").mockReturnValue(Date.now() + hook.RECHECK_AFTER_MS + 1);
    try {
      const sent = await hook.prepareSubmission(TRAY, new AbortController().signal, bound);
      expect(sent?.attachments.map((attachment) => attachment.id)).toEqual([ID]);
    } finally {
      now.mockRestore();
    }
    expect(daemon.via.map(({ type }) => type)).toContain("begin_upload");
    expect(new Set(daemon.via.map(({ client }) => client))).toEqual(new Set([100]));
  });

  it("uploads, names and stores what an image was readied into", async () => {
    vi.stubGlobal("createImageBitmap", async () => ({ width: 8, height: 8, close: () => {} }));
    const context = vi
      .spyOn(HTMLCanvasElement.prototype, "getContext")
      .mockReturnValue({ fillRect: () => {}, drawImage: () => {} } as never);
    const encode = vi
      .spyOn(HTMLCanvasElement.prototype, "toBlob")
      .mockImplementation((done, type) =>
        done(new Blob([new Uint8Array([5, 6])], { type: type ?? "" })),
      );
    try {
      await load();
      render(<Probe tray={TRAY} />);
      act(() => {
        latest?.addFiles([new File([new Uint8Array([1, 2, 3])], "IMG_1.HEIC")]);
      });
      await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);
      expect(daemon.requests.find((request) => request.type === "begin_upload")).toMatchObject({
        name: "IMG_1.jpg",
        size: 2,
        mime_hint: "image/jpeg",
      });
      expect(latest?.tasks[0]?.file.name).toBe("IMG_1.jpg");
      expect(latest?.tasks[0]?.previewUrl).toBe("blob:preview");
      await waitFor(
        () =>
          expect(stored(TRAY)?.[0]).toMatchObject({
            name: "IMG_1.jpg",
            size: 2,
            data: bytesToBase64(new Uint8Array([5, 6])),
          }),
        SLOW,
      );
    } finally {
      context.mockRestore();
      encode.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("sends nothing of a waiting draft to another computer of the same name", async () => {
    await load();
    const kept = await import("@/lib/keptHost");
    /** Whose computer the app is connected to now. */
    let front = "machine:b";
    kept.setKeptHosts({
      ofThread: () => null,
      ofComputer: () => front,
      ofClient: () => front,
      front: () => front,
      countOf: () => 0,
      hasThread: () => false,
      mayTake: () => true,
      remember: () => undefined,
    });
    const tray = newThreadTrayKey(kept.ownedHost("host_a", "machine:a"), "~/code");
    daemon.requests.length = 0;
    try {
      // The box is still the first computer's when the second one comes to the front.
      const view = render(<Probe tray={tray} enabled={false} />);
      act(() => void latest?.addFiles([new File(["abc"], "secret.txt", { type: "text/plain" })]));
      view.rerender(<Probe tray={tray} />);
      act(() => void latest?.addFiles([new File(["def"], "later.txt", { type: "text/plain" })]));
      expect(await latest?.prepareSubmit({ signal: new AbortController().signal })).toBeNull();
      // Nor what comes from outside the box, such as a capture.
      const captured = new File(["ghi"], "capture.txt", { type: "text/plain" });
      act(() => void hook.addAttachmentFiles(tray, [captured], clientNumbered(0) as never));
      // A file that is for the second one, added last: once it leaves, the others would have.
      const theirs = newThreadTrayKey(kept.ownedHost("host_a", "machine:b"), "~/code");
      const own = new File(["jkl"], "own.txt", { type: "text/plain" });
      act(() => void hook.addAttachmentFiles(theirs, [own], clientNumbered(0) as never));
      const begun = () =>
        daemon.requests.filter(({ type }) => type === "begin_upload").map(({ name }) => name);
      await waitFor(() => expect(begun()).toContain("own.txt"), SLOW);
      expect(begun()).toEqual(["own.txt"]);
      expect(latest?.tasks).toHaveLength(3);
      // The first one is back: all go to it.
      front = "machine:a";
      view.rerender(<Probe tray={tray} />);
      await waitFor(() => expect(begun()).toHaveLength(4), SLOW);
    } finally {
      cleanup();
      kept.resetKeptHostsForTests();
    }
  });

  it("waits for the host before uploading what a reload brought back", async () => {
    seed(TRAY, [
      { name: "a.txt", mime: "text/plain", size: 2, data: bytesToBase64(new Uint8Array([1, 2])) },
    ]);
    await load();
    const view = render(<Probe tray={TRAY} enabled={false} />);
    expect(latest?.tasks).toHaveLength(1);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(requested("begin_upload")).toBe(0);
    view.rerender(<Probe tray={TRAY} enabled />);
    await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);
  });

  it("sends a committed attachment by id after a reload, without uploading it again", async () => {
    seed(TRAY, [storedRef()]);
    await load();
    render(<Probe tray={TRAY} />);
    expect(latest?.tasks[0]?.restored?.id).toBe(ID);
    expect(latest?.attachments.map((attachment) => attachment.id)).toEqual([ID]);
    // Not sendable until the daemon confirms it still has the file.
    expect(latest?.blockedReason).toBe(CHECKING);
    await waitFor(() => expect(latest?.blockedReason).toBeNull(), SLOW);
    expect(requested("get_blob")).toBe(1);
    expect(latest?.failed).toBe(false);
    expect(requested("begin_upload")).toBe(0);
  });

  it("leaves another tab's files alone until its box opens again, on its own computer", async () => {
    const key = "att-1";
    seed(TRAY, [{ ...storedRef(), key }]);
    await load();
    const view = render(<Probe tray={TRAY} />);
    await waitFor(() => expect(requested("get_blob")).toBe(1), SLOW);
    expect(latest?.tasks[0]?.restored?.id).toBe(ID);
    // Too large to store before it is uploaded: only this tab has it.
    act(() => void latest?.addFiles([new File([new Uint8Array(800 * 1024)], "large.bin")]));
    await waitFor(() => expect(requested("begin_upload")).toBe(1), SLOW);
    view.unmount();

    // Another tab draws on the picture: bytes that are not uploaded yet. This
    // one has another computer in front.
    const data = bytesToBase64(new Uint8Array([1, 2, 3]));
    seed(TRAY, [{ key, name: "drawn.png", mime: "image/png", size: 3, data }]);
    daemon.via = [];
    window.dispatchEvent(new StorageEvent("storage", { key: attachmentStorageKey(TRAY) }));
    render(<Probe tray={threadTrayKey("host_b", "elsewhere")} />);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(hook.isTrayAsLoaded(TRAY)).toBe(false);
    expect(hook.readTray(TRAY).attachments.map((file) => file.id)).toEqual([ID]);
    expect(daemon.via).toEqual([]);

    // Its box again, with its own computer in front.
    const before = daemon.clients;
    hook.reopenTray(TRAY);
    render(<Probe tray={TRAY} />);
    expect(latest?.tasks.map((task) => task.file.name)).toEqual(["drawn.png", "large.bin"]);
    await waitFor(() => expect(daemon.via.length).toBeGreaterThan(0), SLOW);
    expect(daemon.via.every(({ client }) => client > before)).toBe(true);
    expect(hook.isTrayAsLoaded(TRAY)).toBe(true);
  });

  it("marks a reference the daemon swept as not attached, and forgets it", async () => {
    daemon.swept.add(ID);
    seed(TRAY, [storedRef()]);
    await load();
    render(<Probe tray={TRAY} />);
    await waitFor(() => expect(latest?.failed).toBe(true), SLOW);
    expect(latest?.attachments).toEqual([]);
    expect(latest?.tasks[0]?.failure).toMatchObject({ kind: "error" });
    // Retry cannot bring it back, so the reason asks only for removal.
    expect(latest?.blockedReason).toBe(REMOVE_FAILED);
    await waitFor(() => expect(stored(TRAY)).toBeNull(), SLOW);
  });

  it("forgets the tray as soon as its message is sent", async () => {
    await load();
    render(<Probe tray={TRAY} />);
    const attachment: Attachment = {
      id: ID,
      name: "a.png",
      mime: "image/png",
      size: 4,
      local_path: "",
    };
    act(() => {
      latest?.restore([attachment]);
    });
    await waitFor(() => expect(stored(TRAY)).toHaveLength(1), SLOW);
    act(() => {
      hook.discardAttachmentDrafts(TRAY, latest?.tasks.map((task) => task.key) ?? []);
    });
    // No debounce: a reload right after the send must not bring it back.
    expect(stored(TRAY)).toBeNull();
  });

  it("clears stored trays this session never opened", async () => {
    const other = threadTrayKey("host_a", "th_other");
    seed(other, [storedRef()]);
    await load();
    hook.clearAttachmentDrafts((key) => key === other);
    expect(stored(other)).toBeNull();
  });

  it("keeps an optimistic thread's tray in memory and moves it to the real id", async () => {
    await load();
    const drafts = await import("@/lib/drafts");
    const local = threadTrayKey("host_a", "local-thread-7");
    const view = render(<Probe tray={local} />);
    const attachment: Attachment = {
      id: ID,
      name: "a.png",
      mime: "image/png",
      size: 4,
      local_path: "",
    };
    act(() => {
      latest?.restore([attachment]);
    });
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(stored(local)).toBeNull();

    act(() => {
      drafts.moveLocalThreadDraft("host_a", "local-thread-7", "th_real");
    });
    const real = threadTrayKey("host_a", "th_real");
    expect(stored(real)).toHaveLength(1);
    view.rerender(<Probe tray={real} />);
    expect(latest?.tasks.map((task) => task.restored?.id)).toEqual([ID]);
  });

  it("checks a finished upload again when its draft is reopened after a long time", async () => {
    daemon.commitAs = ID;
    await load();
    const view = render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array([1, 2, 3])], "paste.png", { type: "image/png" })]);
    });
    await waitFor(() => expect(latest?.attachments.map((a) => a.id)).toEqual([ID]), SLOW);
    // The commit is the daemon's word for now: no check, nothing blocks Send.
    expect(latest?.blockedReason).toBeNull();
    expect(requested("get_blob")).toBe(0);
    // Stored by reference, with the daemon's answer on whether it has a thumbnail.
    await waitFor(() => expect(stored(TRAY)?.[0]?.blob).toMatchObject({ id: ID }), SLOW);
    expect(stored(TRAY)?.[0]?.blob?.thumbnail).toBe(false);
    view.unmount();

    // Reopened soon: still trusted.
    const soon = render(<Probe tray={TRAY} />);
    expect(latest?.blockedReason).toBeNull();
    soon.unmount();

    // Reopened after the daemon's sweep could have run, and it did: the file
    // this page still holds goes up again instead of asking for it.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(Date.now() + hook.RECHECK_AFTER_MS + 1_000);
    daemon.swept.add(ID);
    render(<Probe tray={TRAY} />);
    expect(latest?.blockedReason).toBe(CHECKING);
    await waitFor(() => expect(requested("begin_upload")).toBe(2), SLOW);
    await waitFor(() => expect(latest?.attachments.map((a) => a.id)).toEqual([ID]), SLOW);
    expect(requested("get_blob")).toBe(1);
    expect(latest?.failed).toBe(false);
    expect(latest?.blockedReason).toBeNull();
  });

  it("keeps a committed small file's bytes, and uploads them again after a sweep", async () => {
    daemon.commitAs = ID;
    await load();
    render(<Probe tray={TRAY} />);
    const bytes = new Uint8Array([1, 2, 3]);
    act(() => {
      latest?.addFiles([new File([bytes], "paste.png", { type: "image/png" })]);
    });
    // Stored by reference and with its bytes.
    await waitFor(() => expect(stored(TRAY)?.[0]?.blob).toMatchObject({ id: ID }), SLOW);
    await waitFor(() => expect(stored(TRAY)?.[0]?.data).toBe(bytesToBase64(bytes)), SLOW);

    // A reload the next day: the daemon swept the file, the draft kept it.
    cleanup();
    daemon.requests = [];
    daemon.via = [];
    daemon.swept.add(ID);
    const NEW_ID = "ef".repeat(32);
    daemon.commitAs = NEW_ID;
    await load();
    render(<Probe tray={TRAY} />);
    const key = latest?.tasks[0]?.key;
    const submitting = latest?.prepareSubmit();
    const submission = await submitting;
    // The send carries the file uploaded again, on the same chip.
    expect(submission?.attachments.map((attachment) => attachment.id)).toEqual([NEW_ID]);
    expect(submission?.keys).toEqual([key]);
    expect(requested("begin_upload")).toBe(1);
    expect(latest?.failed).toBe(false);
    // The computer that answered the check took the upload again.
    const checkedOn = daemon.via.find((call) => call.type === "get_blob")?.client;
    expect(checkedOn).toBeDefined();
    expect(daemon.via.find((call) => call.type === "begin_upload")?.client).toBe(checkedOn);
  });

  it("keeps a restored reference's missing thumbnail from being asked for", async () => {
    seed(TRAY, [
      {
        ...storedRef(),
        blob: { id: ID, name: "shot.png", mime: "image/png", size: 4, thumbnail: false },
      },
    ]);
    await load();
    render(<Probe tray={TRAY} />);
    expect(latest?.tasks[0]?.thumbnail).toBe(false);
  });

  it("takes sent files out of the tray they were sent from after the pane moved", async () => {
    await load();
    const a = TRAY;
    const b = threadTrayKey("host_a", `${TRAY}-other`);
    const attachment = (id: string): Attachment => ({
      id,
      name: `${id.slice(0, 4)}.png`,
      mime: "image/png",
      size: 4,
      local_path: "",
    });
    const view = render(<Probe tray={a} />);
    act(() => {
      latest?.restore([attachment(ID)]);
    });
    await waitFor(() => expect(stored(a)).toHaveLength(1), SLOW);
    // What the composer captured when Send was pressed.
    const discard = latest?.discard;
    const sent = latest?.tasks.map((task) => task.key) ?? [];

    // The pane shows thread B, which has a draft file of its own.
    view.rerender(<Probe tray={b} />);
    act(() => {
      latest?.restore([attachment("ef".repeat(32))]);
    });
    await waitFor(() => expect(stored(b)).toHaveLength(1), SLOW);

    // The send for A finishes now.
    act(() => {
      discard?.(sent);
    });
    expect(stored(a)).toBeNull();
    expect(stored(b)).toHaveLength(1);
    expect(latest?.tasks).toHaveLength(1);
    view.rerender(<Probe tray={a} />);
    expect(latest?.tasks).toEqual([]);
  });

  it("confirms files at submit even when an idle composer crossed the window", async () => {
    daemon.commitAs = ID;
    await load();
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array([1, 2, 3])], "paste.png", { type: "image/png" })]);
    });
    await waitFor(() => expect(latest?.attachments.map((a) => a.id)).toEqual([ID]), SLOW);
    const prepare = latest?.prepareSubmit;

    // Fresh: submit sends it without asking the daemon.
    await expect(prepare?.()).resolves.toMatchObject({ attachments: [{ id: ID }] });
    expect(requested("get_blob")).toBe(0);

    // The composer sits idle past the window: nothing renders, and the
    // render-time reason still allows Send.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(Date.now() + hook.RECHECK_AFTER_MS + 1_000);
    expect(latest?.blockedReason).toBeNull();
    await expect(prepare?.()).resolves.toMatchObject({ attachments: [{ id: ID }] });
    expect(requested("get_blob")).toBe(1);

    // Past the window again, and the daemon has swept it meanwhile: the
    // submit uploads the file this page holds again and sends that.
    vi.setSystemTime(Date.now() + hook.RECHECK_AFTER_MS + 1_000);
    daemon.swept.add(ID);
    let answer: unknown;
    await act(async () => {
      answer = await prepare?.();
    });
    expect(answer).toMatchObject({ attachments: [{ id: ID }] });
    expect(requested("get_blob")).toBe(2);
    expect(requested("begin_upload")).toBe(2);
    expect(latest?.blockedReason).toBeNull();
  });

  it("submits nothing while an upload is still running", async () => {
    await load();
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array([1])], "slow.png", { type: "image/png" })]);
    });
    await expect(latest?.prepareSubmit()).resolves.toBeNull();
  });

  it("keeps a file added while the send waited", async () => {
    await load();
    const attachment = (id: string): Attachment => ({
      id,
      name: `${id.slice(0, 4)}.png`,
      mime: "image/png",
      size: 4,
      local_path: "",
    });
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.restore([attachment(ID)]);
    });
    const submission = await latest?.prepareSubmit();
    expect(submission?.attachments.map((a) => a.id)).toEqual([ID]);
    const sent = submission?.keys ?? [];
    expect(sent).toEqual([latest?.tasks[0]?.key]);
    act(() => {
      latest?.restore([attachment("ef".repeat(32))]);
    });
    act(() => {
      latest?.discard(sent);
    });
    expect(latest?.tasks.map((task) => task.restored?.id)).toEqual(["ef".repeat(32)]);
    expect(stored(TRAY)?.map((item) => item.blob?.id)).toEqual(["ef".repeat(32)]);
  });

  it("keeps a redraw made after the send took its copy of a chip", async () => {
    daemon.commitAs = ID;
    await load();
    render(<Probe tray={TRAY} />);
    const image = (byte: number) =>
      new File([new Uint8Array([byte])], "shot.png", { type: "image/png" });
    act(() => {
      latest?.addFiles([image(1)]);
    });
    await waitFor(() => expect(latest?.attachments).toHaveLength(1), SLOW);
    const sent = await latest?.prepareSubmit();
    const key = sent?.keys[0];
    if (!sent || !key) throw new Error("Missing submission");
    daemon.commitAs = "ef".repeat(32);
    act(() => {
      hook.replaceAttachmentFile(key, image(2), null);
    });
    await waitFor(() => expect(latest?.attachments[0]?.id).toBe(daemon.commitAs), SLOW);
    act(() => {
      latest?.discard(sent.keys, sent.attachments);
    });
    expect(latest?.tasks[0]?.key).toBe(key);
    expect(latest?.attachments[0]?.id).toBe(daemon.commitAs);
  });

  it("drops a failed start's tray and stops its upload", async () => {
    await load();
    const { drafts } = await import("@/lib/drafts");
    const local = threadTrayKey("host_a", `local-thread-${trayCounter}`);
    render(<Probe tray={local} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array([1])], "a.png", { type: "image/png" })]);
    });
    const upload = latest?.tasks[0]?.uploader;
    expect(upload).toBeDefined();

    // What `failStart` does for the thread that never existed.
    act(() => {
      drafts.clearThreadDraft("host_a", `local-thread-${trayCounter}`);
    });
    expect(latest?.tasks).toEqual([]);
    expect(upload?.getSnapshot().phase).toBe("cancelled");
  });

  it("keeps a second chip of the same screenshot pasted while the first was sent", async () => {
    daemon.commitAs = ID;
    await load();
    render(<Probe tray={TRAY} />);
    const screenshot = () =>
      new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    act(() => {
      latest?.addFiles([screenshot()]);
    });
    await waitFor(() => expect(latest?.attachments).toHaveLength(1), SLOW);
    const submission = await latest?.prepareSubmit();
    expect(submission?.keys).toHaveLength(1);

    // The same screenshot again while the send is out: same content, same
    // blob id, but a different chip.
    act(() => {
      latest?.addFiles([screenshot()]);
    });
    await waitFor(() => expect(latest?.attachments).toHaveLength(2), SLOW);
    expect(latest?.attachments.map((a) => a.id)).toEqual([ID, ID]);

    act(() => {
      latest?.discard(submission?.keys ?? []);
    });
    expect(latest?.tasks).toHaveLength(1);
    expect(latest?.tasks[0]?.key).not.toBe(submission?.keys[0]);
    await waitFor(() => expect(stored(TRAY)).toHaveLength(1), SLOW);
    expect(stored(TRAY)?.[0]?.key).toBe(latest?.tasks[0]?.key);
  });

  it("keeps each chip's own id across a reload, so a saved start can discard it", async () => {
    seed(TRAY, [
      { ...storedRef(), key: "restored-kept" },
      { ...storedRef(), key: "restored-sent" },
    ]);
    await load();
    render(<Probe tray={TRAY} />);
    expect(latest?.tasks.map((task) => task.key)).toEqual(["restored-kept", "restored-sent"]);
    act(() => {
      hook.discardAttachmentDrafts(TRAY, ["restored-sent"]);
    });
    expect(latest?.tasks.map((task) => task.key)).toEqual(["restored-kept"]);
    expect(stored(TRAY)?.map((item) => item.key)).toEqual(["restored-kept"]);
  });

  it("keeps files picked while the host was out of reach, and uploads them once it is back", async () => {
    daemon.commitAs = "ab".repeat(32);
    await load();
    const view = render(<Probe tray={TRAY} enabled={false} />);
    act(() => {
      expect(latest?.addFiles([new File(["abc"], "shot.txt")])).toBe(1);
    });
    expect(latest?.tasks).toHaveLength(1);
    expect(latest?.sendBlockedReason).toBe("off");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(requested("begin_upload")).toBe(0);

    view.rerender(<Probe tray={TRAY} enabled />);
    await waitFor(() => expect(latest?.attachments).toHaveLength(1), SLOW);
    expect(latest?.sendBlockedReason).toBeNull();
  });

  it("holds a reload for a file too large to store whose upload failed, until it is removed", async () => {
    await load();
    const { isBusy } = await import("@/lib/platform/otaSafeApply");
    daemon.refuses = true;
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File([new Uint8Array(MAX_STORED_FILE_BYTES + 1)], "large.bin")]);
    });
    await waitFor(() => expect(latest?.failed).toBe(true), SLOW);
    expect(isBusy()).toBe(true);
    act(() => latest?.remove(latest.tasks[0]?.key ?? ""));
    expect(latest?.tasks).toEqual([]);
    expect(isBusy()).toBe(false);
  });

  it("uploads what waited on the connection there is by then", async () => {
    await load();
    const view = render(<Probe tray={TRAY} enabled={false} />);
    act(() => {
      latest?.addFiles([new File(["abc"], "shot.txt")]);
    });
    // Signing in or pairing again meanwhile replaces the client.
    const before = daemon.clients;
    daemon.via = [];
    view.rerender(<Probe tray={TRAY} enabled />);
    await waitFor(
      () => expect(daemon.via.some(({ type }) => type === "begin_upload")).toBe(true),
      SLOW,
    );
    expect(daemon.via.every(({ client }) => client > before)).toBe(true);
    expect(latest?.tasks).toHaveLength(1);
  });

  it("does not block a send of words alone while the host is out of reach", async () => {
    await load();
    render(<Probe tray={TRAY} enabled={false} />);
    expect(latest?.sendBlockedReason).toBeNull();
    expect(latest?.blockedReason).toBe("off");
  });

  it("waits for running uploads when the send asks it to, until it is aborted", async () => {
    await load();
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File(["abc"], "a.txt"), new File(["abd"], "b.txt")]);
    });
    // The upload holds the tray, not the send that waits for it.
    expect(latest?.blockedReason).toBe("Wait for the attachments to finish uploading.");
    expect(latest?.sendBlockedReason).toBeNull();
    // Every upload stays in flight here.
    const wait = new AbortController();
    let settled = false;
    const pending = latest?.prepareSubmit({ signal: wait.signal }).then((submission) => {
      settled = true;
      return submission;
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(settled).toBe(false);
    wait.abort();
    expect(await pending).toBeNull();
    // Its chips stay.
    expect(latest?.tasks).toHaveLength(2);

    // Removed while the send waits: it goes without them.
    const second = latest?.prepareSubmit({ signal: new AbortController().signal });
    act(() => {
      for (const task of latest?.tasks ?? []) latest?.remove(task.key);
    });
    expect(await second).toEqual({ keys: [], attachments: [] });
  });

  it("does not upload a file again that was removed while it was looked for", async () => {
    seed(TRAY, [{ ...storedRef(), key: "gone", data: bytesToBase64(new Uint8Array(4)) }]);
    const hook = await load();
    expect(hook.readTray(TRAY).keys).toEqual(["gone"]);
    daemon.swept.add(ID);
    const signal = new AbortController().signal;
    const pending = hook.prepareSubmission(TRAY, signal, clientNumbered(102) as never);
    expect(requested("get_blob")).toBe(1);
    hook.discardAttachmentDrafts(TRAY, ["gone"]);
    expect(await pending).toEqual({ keys: [], attachments: [] });
    expect(requested("begin_upload")).toBe(0);
  });

  it("sends nothing when it is cancelled during the last check of its files", async () => {
    seed(TRAY, [{ ...storedRef(), key: "due" }]);
    const hook = await load();
    expect(hook.readTray(TRAY).keys).toEqual(["due"]);
    const wait = new AbortController();
    const pending = hook.prepareSubmission(TRAY, wait.signal, clientNumbered(101) as never);
    expect(requested("get_blob")).toBe(1);
    wait.abort();
    expect(await pending).toBeNull();
    expect(hook.readTray(TRAY).keys).toEqual(["due"]);
  });

  it("sends what finished uploading while the send waited", async () => {
    daemon.commitAs = "ab".repeat(32);
    await load();
    render(<Probe tray={TRAY} />);
    act(() => {
      latest?.addFiles([new File(["abc"], "a.txt")]);
    });
    const submission = await act(() =>
      latest?.prepareSubmit({ signal: new AbortController().signal }),
    );
    expect(submission?.attachments.map((attachment) => attachment.id)).toEqual(["ab".repeat(32)]);
    expect(submission?.keys).toEqual([latest?.tasks[0]?.key]);
  });

  it("does not send a chip removed while the submit check ran", async () => {
    const other = "ef".repeat(32);
    seed(TRAY, [
      { ...storedRef(), key: "keep" },
      {
        name: "other.png",
        mime: "image/png",
        size: 4,
        key: "drop",
        blob: { id: other, name: "other.png", mime: "image/png", size: 4 },
      },
    ]);
    await load();
    // The host is unreachable at first, so nothing checks the references
    // until Send asks.
    const view = render(<Probe tray={TRAY} enabled={false} />);
    view.rerender(<Probe tray={TRAY} enabled />);
    let pending: Promise<unknown> | undefined;
    act(() => {
      pending = latest?.prepareSubmit();
      // Removed while the check is out.
      latest?.remove("drop");
    });
    let submission: unknown;
    await act(async () => {
      submission = await pending;
    });
    expect(submission).toEqual({
      keys: ["keep"],
      attachments: [expect.objectContaining({ id: ID })],
    });
  });
});
