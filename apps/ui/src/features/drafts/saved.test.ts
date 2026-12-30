// @vitest-environment jsdom
/** The list of new-thread drafts looks at them and changes nothing. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  attachmentStorageKey,
  newThreadTrayKey,
  type StoredAttachment,
} from "@/features/attachments/trayIndex";
import { referencesKey } from "@/lib/composerReferences";
import { DRAFT_MAX_AGE_MS, draftStorageKey } from "@/lib/drafts";

const uploads = vi.hoisted(() => ({ loaded: 0, clients: 0, writes: 0, stashes: 0 }));
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => {
    uploads.clients += 1;
    return {
      request: () => new Promise(() => undefined),
      getSnapshot: () => ({ status: "online" }),
      onBinary: () => () => undefined,
      onStatus: () => () => undefined,
    };
  },
}));
vi.mock("@/features/attachments/use-attachments", async (importOriginal) => {
  uploads.loaded += 1;
  return await importOriginal<typeof import("@/features/attachments/use-attachments")>();
});

vi.mock("@/features/attachments/persistence", async (importOriginal) => {
  uploads.writes += 1;
  return await importOriginal<typeof import("@/features/attachments/persistence")>();
});
vi.mock("@/lib/promptStash", async (importOriginal) => {
  uploads.stashes += 1;
  return await importOriginal<typeof import("@/lib/promptStash")>();
});

const HOSTS = new Set(["host_a"]);
let saved: typeof import("./saved");

const words = (host: string, target: string, value: object, updatedAt = Date.now()) =>
  window.localStorage.setItem(
    draftStorageKey("new-thread", host, target),
    JSON.stringify({ text: "", nonce: "n", updatedAt, ...value }),
  );
const files = (host: string, target: string, name: string, updatedAt = Date.now()) => {
  const items: StoredAttachment[] = [
    { key: `att-${name}`, name, mime: "image/png", size: 3, data: "AQID" },
  ];
  window.localStorage.setItem(
    attachmentStorageKey(newThreadTrayKey(host, target)),
    JSON.stringify({ updatedAt, items }),
  );
};
const chips = (host: string, target: string, title: string) =>
  window.localStorage.setItem(
    referencesKey("new-thread", host, target),
    JSON.stringify([{ kind: "thread", threadId: "thr_1", host, title }]),
  );
const listed = () =>
  saved.savedNewThreadDrafts(HOSTS).map(({ workspace, title }) => [workspace, title]);
const stored = () => JSON.stringify(Object.entries(window.localStorage).sort());

beforeEach(async () => {
  window.localStorage.clear();
  vi.resetModules();
  uploads.loaded = 0;
  uploads.clients = 0;
  uploads.writes = 0;
  uploads.stashes = 0;
  saved = await import("./saved");
});
afterEach(() => vi.restoreAllMocks());

describe("savedNewThreadDrafts", () => {
  it("finds words, files and chips alone, newest first, without loading a file", () => {
    const now = Date.now();
    words("host_a", "/words", { text: "\n  Fix it\nmore" }, now - 2000);
    files("host_a", "/files", "shot.png", now - 1000);
    chips("host_a", "/v1.2/chips", "Other thread");
    const before = stored();

    expect(listed()).toEqual([
      ["/files", "shot.png"],
      ["/words", "Fix it"],
      ["/v1.2/chips", "Other thread"],
    ]);
    expect(uploads).toEqual({ loaded: 0, clients: 0, writes: 0, stashes: 0 });
    expect(stored()).toBe(before);
  });

  it("does not read what belongs to another computer", () => {
    words("host_b", "/p", { text: "theirs" });
    files("host_b", "/p", "theirs.png");
    chips("host_b", "/p", "Theirs");
    const read = vi.spyOn(Storage.prototype, "getItem");
    expect(listed()).toEqual([]);
    expect(read).not.toHaveBeenCalled();
  });

  it("lists a draft with several parts once", () => {
    words("host_a", "/p", { text: "words" });
    files("host_a", "/p", "shot.png");
    chips("host_a", "/p", "Other thread");
    expect(listed()).toEqual([["/p", "words"]]);
  });

  it("leaves out blank words, unless a file or chip is with them", () => {
    words("host_a", "/blank", { text: " \n\t " });
    words("host_a", "/mode", { pickedMode: "plan" });
    words("host_a", "/file", { text: "  " });
    files("host_a", "/file", "shot.png");
    expect(listed()).toEqual([["/file", "shot.png"]]);
  });

  it("leaves out expired and broken drafts, and does not remove them", () => {
    const old = Date.now() - DRAFT_MAX_AGE_MS - 1000;
    words("host_a", "/old", { text: "old" }, old);
    files("host_a", "/old-files", "old.png", old);
    window.localStorage.setItem(attachmentStorageKey(newThreadTrayKey("host_a", "/bad")), "{");
    const before = stored();
    expect(listed()).toEqual([]);
    expect(stored()).toBe(before);
  });

  it("finds a file only this session holds", async () => {
    const { addAttachmentFiles } = await import("@/features/attachments/use-attachments");
    const { getClient } = await import("@/lib/store/appStore");
    const tray = newThreadTrayKey("host_a", "/live");
    addAttachmentFiles(tray, [new File(["abc"], "live.txt", { type: "text/plain" })], getClient());
    expect(window.localStorage.getItem(attachmentStorageKey(tray))).toBeNull();
    expect(listed()).toEqual([["/live", "live.txt"]]);
  });
});
