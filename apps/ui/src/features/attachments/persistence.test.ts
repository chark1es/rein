import { describe, expect, it } from "vitest";

import { DRAFT_MAX_AGE_MS, type DraftStorage } from "@/lib/drafts";
import { MAX_SPARE_BYTES } from "@/lib/spareBytes";
import {
  ATTACHMENT_KEY_PREFIX,
  attachmentStorageKey,
  base64ToBytes,
  boundTrayItems,
  bytesToBase64,
  createAttachmentStore,
  isPersistentTrayKey,
  MAX_STORED_FILE_BYTES,
  MAX_STORED_TRAY_BYTES,
  newThreadTrayKey,
  parseAttachmentStorageKey,
  parseStoredTray,
  type StoredAttachment,
  threadTrayKey,
} from "./persistence";

class MemoryStorage implements DraftStorage {
  readonly values = new Map<string, string>();
  /** When set, a write longer than this many characters throws like a full quota. */
  quota: number | null = null;
  /** When set, a write that takes the whole store past this many characters throws. */
  total: number | null = null;

  get length(): number {
    return this.values.size;
  }
  key(index: number): string | null {
    return [...this.values.keys()][index] ?? null;
  }
  getItem(key: string): string | null {
    return this.values.get(key) ?? null;
  }
  setItem(key: string, value: string): void {
    if (this.quota !== null && value.length > this.quota) throw new Error("QuotaExceededError");
    if (this.total !== null) {
      let others = 0;
      for (const [other, text] of this.values) if (other !== key) others += text.length;
      if (others + value.length > this.total) throw new Error("QuotaExceededError");
    }
    this.values.set(key, value);
  }
  removeItem(key: string): void {
    this.values.delete(key);
  }
}

const ID = "ab".repeat(32);

function ref(name = "shot.png", size = 2048): StoredAttachment {
  return { name, mime: "image/png", size, blob: { id: ID, name, mime: "image/png", size } };
}

function bytes(name: string, size: number): StoredAttachment {
  return {
    key: `att-${name}`,
    name,
    mime: "image/png",
    size,
    data: "x".repeat(Math.ceil((size * 4) / 3)),
  };
}

describe("tray keys", () => {
  it("round-trip through storage keys, separators and all", () => {
    const tray = newThreadTrayKey("host.a", "~/code/api.v2");
    const key = attachmentStorageKey(tray);
    expect(key.startsWith(ATTACHMENT_KEY_PREFIX)).toBe(true);
    expect(parseAttachmentStorageKey(key)).toBe(tray);
    expect(parseAttachmentStorageKey("rein.draft.v2.thread.a.b")).toBeNull();
  });

  it("keep an optimistic thread's tray out of storage", () => {
    expect(isPersistentTrayKey(threadTrayKey("host_a", "local-thread-1"))).toBe(false);
    expect(isPersistentTrayKey(threadTrayKey("host_a", "th_1"))).toBe(true);
    expect(isPersistentTrayKey(newThreadTrayKey("host_a", "~/code"))).toBe(true);
  });

  it("differ per host for the same thread id", () => {
    expect(threadTrayKey("host_a", "th_1")).not.toBe(threadTrayKey("host_b", "th_1"));
  });
});

describe("stored trays", () => {
  it("parse only well-formed items", () => {
    const raw = JSON.stringify({
      updatedAt: 1,
      items: [ref(), { name: "x", mime: "text/plain", size: 1 }, { name: 1 }, bytes("b.png", 10)],
    });
    const tray = parseStoredTray(raw);
    expect(tray?.items.map((item) => item.name)).toEqual(["shot.png", "b.png"]);
    expect(parseStoredTray("{")).toBeNull();
    expect(parseStoredTray(JSON.stringify({ updatedAt: 1, items: [] }))).toBeNull();
  });

  it("keep whether the daemon made a thumbnail, and drop a malformed flag", () => {
    const blob = { id: ID, name: "a.png", mime: "image/png", size: 1 };
    const raw = (thumbnail: unknown) =>
      JSON.stringify({
        updatedAt: 1,
        items: [{ name: "a.png", mime: "image/png", size: 1, blob: { ...blob, thumbnail } }],
      });
    expect(parseStoredTray(raw(false))?.items[0]?.blob?.thumbnail).toBe(false);
    expect(parseStoredTray(raw("yes"))?.items[0]?.blob).toEqual(blob);
  });

  it("keep a committed file's small bytes beside its reference, to upload after a sweep", () => {
    const committed = { ...ref(), data: "AAAA" };
    expect(boundTrayItems([committed])).toEqual([committed]);
    expect(parseStoredTray(JSON.stringify({ updatedAt: 1, items: [committed] }))?.items).toEqual([
      committed,
    ]);
  });

  it("give the byte budget to files not committed yet first", () => {
    const committed = { ...ref("kept.png", 700 * 1024), data: "x".repeat(10) };
    const pending = bytes("pending.png", 600 * 1024);
    const kept = boundTrayItems([committed, pending]);
    // The committed file keeps its reference; the pending one its bytes.
    expect(kept).toEqual([ref("kept.png", 700 * 1024), pending]);
  });

  it("drop the bytes of files over the per-file and per-tray caps", () => {
    const small = bytes("small.png", 512 * 1024);
    const large = bytes("large.png", MAX_STORED_FILE_BYTES + 1);
    const second = bytes("second.png", MAX_STORED_TRAY_BYTES - 512 * 1024 + 1);
    const kept = boundTrayItems([small, large, second, ref()]);
    expect(kept.map((item) => item.name)).toEqual(["small.png", "shot.png"]);
  });

  it("encode bytes to base64 and back", () => {
    const original = new Uint8Array(70_000).map((_, index) => index % 251);
    const decoded = base64ToBytes(bytesToBase64(original));
    expect(decoded).toEqual(original);
    expect(base64ToBytes("not base64!")).toBeNull();
  });
});

describe("the attachment store", () => {
  it("writes, reads back and removes an emptied tray", () => {
    const storage = new MemoryStorage();
    const store = createAttachmentStore(storage, { now: () => 1_000 });
    const tray = threadTrayKey("host_a", "th_1");
    store.write(tray, [ref()]);
    expect(store.read(tray)?.items).toEqual([ref()]);
    expect(store.trayKeys()).toEqual([tray]);
    store.write(tray, []);
    expect(storage.length).toBe(0);
  });

  it("keeps the references when the quota refuses the bytes", () => {
    const storage = new MemoryStorage();
    storage.quota = 1_000;
    const store = createAttachmentStore(storage);
    const tray = threadTrayKey("host_a", "th_1");
    store.write(tray, [bytes("pending.png", 4_000), ref()]);
    expect(store.read(tray)?.items).toEqual([ref()]);
  });

  it("gives up bytes from the end on a full quota, never erasing what was stored", () => {
    const storage = new MemoryStorage();
    const store = createAttachmentStore(storage);
    const tray = threadTrayKey("host_a", "th_1");
    const first = bytes("first.png", 600);
    store.write(tray, [first]);
    expect(store.read(tray)?.items).toEqual([first]);

    // A second pending file no longer fits: the first keeps its bytes.
    storage.quota = 1_400;
    store.write(tray, [first, bytes("second.png", 600)]);
    expect(store.read(tray)?.items).toEqual([first]);

    // Nothing fits at all: what the key held stays.
    storage.quota = 10;
    store.write(tray, [first, bytes("third.png", 600)]);
    expect(store.read(tray)?.items).toEqual([first]);
  });

  it("gives up a committed file's spare bytes first on a full quota, keeping its reference", () => {
    const storage = new MemoryStorage();
    const store = createAttachmentStore(storage);
    const tray = threadTrayKey("host_a", "th_1");
    const committed = { ...ref("done.png", 600), data: "y".repeat(800) };
    const pending = bytes("pending.png", 600);
    storage.quota = 1_600;
    store.write(tray, [committed, pending]);
    expect(store.read(tray)?.items).toEqual([ref("done.png", 600), pending]);
  });

  it("keeps spare copies within one budget across trays, newest trays first", () => {
    const storage = new MemoryStorage();
    let clock = 1_000;
    const store = createAttachmentStore(storage, { now: () => clock });
    // Each tray's copy fits its own caps; three together are over the budget.
    const size = Math.floor(MAX_SPARE_BYTES / 2.5);
    const spare = (name: string) => ({ ...ref(name, size), data: "y".repeat(size) });
    const trays = ["th_1", "th_2", "th_3"].map((id) => threadTrayKey("host_a", id));
    for (const [index, tray] of trays.entries()) {
      clock += 1;
      store.write(tray, [spare(`shot-${index}.png`)]);
    }
    // The oldest keeps its reference only; the two newest keep their bytes.
    expect(store.read(trays[0] as string)?.items).toEqual([ref("shot-0.png", size)]);
    expect(store.read(trays[1] as string)?.items[0]?.data).toBeDefined();
    expect(store.read(trays[2] as string)?.items[0]?.data).toBeDefined();
  });

  it("gives up other trays' spare copies on a full quota before this tray's", () => {
    const storage = new MemoryStorage();
    let clock = 1_000;
    const store = createAttachmentStore(storage, { now: () => clock });
    const older = threadTrayKey("host_a", "th_old");
    const current = threadTrayKey("host_a", "th_now");
    store.write(older, [{ ...ref("old.png", 600), data: "o".repeat(800) }]);
    // Room for one tray with bytes and one without.
    storage.total = (storage.getItem(attachmentStorageKey(older))?.length ?? 0) + 400;
    clock += 1;
    const mine = { ...ref("now.png", 600), data: "n".repeat(800) };
    store.write(current, [mine]);
    expect(store.read(current)?.items).toEqual([mine]);
    expect(store.read(older)?.items).toEqual([ref("old.png", 600)]);
  });

  it("never brings back a sent file when the quota refuses the tray after the send", () => {
    const storage = new MemoryStorage();
    const store = createAttachmentStore(storage);
    const tray = threadTrayKey("host_a", "th_1");
    const sent = { ...ref("sent.png"), key: "restored-sent" };
    const pending = bytes("pending.png", 600);
    store.write(tray, [sent, pending]);

    // The send took `sent` out of the tray; storage is now too full for
    // anything, even the tray without it.
    storage.quota = 10;
    store.write(tray, [pending]);
    const items = store.read(tray)?.items ?? [];
    expect(items.map((item) => item.key)).not.toContain("restored-sent");
  });

  it("keeps the stored items still in the tray when nothing new fits", () => {
    const storage = new MemoryStorage();
    const store = createAttachmentStore(storage);
    const tray = threadTrayKey("host_a", "th_1");
    const kept = { ...ref("kept.png"), key: "restored-kept" };
    const gone = { ...ref("gone.png"), key: "restored-gone" };
    store.write(tray, [kept, gone]);
    const before = storage.getItem(attachmentStorageKey(tray))?.length ?? 0;

    // Only the trimmed record fits now.
    storage.quota = before - 1;
    store.write(tray, [kept, bytes("big.png", 6_000)]);
    expect(store.read(tray)?.items.map((item) => item.key)).toEqual(["restored-kept"]);
  });

  it("drops expired and corrupt trays, then the oldest past the cap", () => {
    const storage = new MemoryStorage();
    const now = 10 * DRAFT_MAX_AGE_MS;
    const put = (tray: string, updatedAt: number) =>
      storage.setItem(attachmentStorageKey(tray), JSON.stringify({ updatedAt, items: [ref()] }));
    put("old", now - DRAFT_MAX_AGE_MS - 1);
    put("a", now - 3);
    put("b", now - 2);
    put("c", now - 1);
    storage.setItem(attachmentStorageKey("broken"), "{");
    const store = createAttachmentStore(storage, { now: () => now, maxTrays: 2 });
    expect(store.read("c")).not.toBeNull();
    expect(store.trayKeys().sort()).toEqual(["b", "c"]);
  });

  it("keeps working without storage", () => {
    const store = createAttachmentStore(null);
    store.write("tray", [ref()]);
    expect(store.read("tray")).toBeNull();
    expect(store.trayKeys()).toEqual([]);
  });
});
