// @vitest-environment jsdom

import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Attachment, ClientRequest } from "@/gen";
import {
  attachmentStorageKey,
  bytesToBase64,
  type StoredAttachment,
  threadTrayKey,
} from "./persistence";

type Request = ClientRequest & { type: string };

const daemon = vi.hoisted(() => ({
  requests: [] as { type: string; [key: string]: unknown }[],
  /** Which blob ids the daemon has swept. */
  swept: new Set<string>(),
}));

vi.mock("./picker", () => ({ pickWithDesktop: () => Promise.resolve([]) }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    onBinary: () => () => undefined,
    sendBinary: () => undefined,
    request: (request: Request) => {
      daemon.requests.push(request as { type: string });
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
  }),
}));

type Hook = typeof import("./use-attachments");
let latest: ReturnType<Hook["useAttachmentDrafts"]> | undefined;

/** Reading a file, hashing it and the store's debounce, on a loaded machine. */
const SLOW = { timeout: 5_000 };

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
  URL.createObjectURL = vi.fn(() => "blob:preview");
  URL.revokeObjectURL = vi.fn();
});

afterEach(() => {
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
    await waitFor(() => expect(requested("get_blob")).toBe(1), SLOW);
    expect(latest?.failed).toBe(false);
    expect(requested("begin_upload")).toBe(0);
  });

  it("marks a reference the daemon swept as not attached, and forgets it", async () => {
    daemon.swept.add(ID);
    seed(TRAY, [storedRef()]);
    await load();
    render(<Probe tray={TRAY} />);
    await waitFor(() => expect(latest?.failed).toBe(true), SLOW);
    expect(latest?.attachments).toEqual([]);
    expect(latest?.tasks[0]?.failure).toMatchObject({ kind: "error" });
    expect(latest?.blockedReason).not.toBeNull();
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
      latest?.clear();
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
});
