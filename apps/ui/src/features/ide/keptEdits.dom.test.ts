// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { reachDaemon } from "@/test/workOwner";
import type { IdeTab } from "./tabs";

let idb: FakeIndexedDb;
const place = { host: "studio", path: "/w" };
const stored = () =>
  [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text);
/** What is stored is this, or will be once what waits is written. */
const stores = (...texts: string[]) =>
  vi.waitFor(() => expect(stored()).toEqual(texts), { timeout: 2_000 });

/** A window of the app with one workspace open on a computer. */
async function openWindow(hostKey = "journal:a") {
  vi.resetModules();
  const edits = await import("./keptEdits");
  const { createTab } = await import("./tabs");
  const modules = {
    ...(await import("@/lib/store/cache/keptWork")),
    ...(await import("@/lib/store/cache/instance")),
  };
  let tabs: readonly IdeTab[] = [];
  edits.followKeptEdits(
    () => tabs.filter((tab) => tab.content !== tab.savedContent),
    () => undefined,
    () => undefined,
  );
  const bind = (key: string, on: string) =>
    edits.bindEdits(key, reachDaemon(on, "local", key, modules), place);
  const back = await bind("w", hostKey);
  const show = (next: readonly IdeTab[]) => {
    const before = tabs;
    tabs = next;
    edits.keepEdits("w", before, next);
  };
  return {
    ...edits,
    bind,
    back: back.map(({ rest, value, take }) => {
      take();
      return edits.tabFromKept("w", rest[0] ?? "", value);
    }),
    show,
    edit: (file: string, content: string) =>
      ({
        ...createTab(file),
        content,
        savedContent: "as it was",
        etag: "e1",
        loading: false,
      }) as IdeTab,
  };
}

beforeEach(() => {
  localStorage.clear();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
});
afterEach(() => vi.unstubAllGlobals());

it("keeps the edit of a window that still has it open when another one closes the same", async () => {
  const first = await openWindow();
  first.show([first.edit("a.ts", "half done")]);
  await stores("half done");
  const second = await openWindow();
  expect(second.back).toHaveLength(1);
  second.show(second.back);
  // Closed there without saving. The first one has typed nothing since.
  second.show([]);
  await stores();
  await stores("half done");
  // Closed here too, it is gone.
  first.show([]);
  await stores();
});

it("brings back words undone while a save was out as unsaved, whatever the file holds", async () => {
  const first = await openWindow();
  // The base is these words again, and whether the save landed is not known.
  first.show([{ ...first.edit("a.ts", "as it was"), unsettled: true }]);
  await stores("as it was");
  const [back] = (await openWindow()).back;
  if (!back) throw new Error("nothing came back");
  expect(back.content).toBe("as it was");
  const { isDirty } = await import("./tabs");
  // The read is done, and found other words than these.
  expect(isDirty({ ...back, unsettled: false })).toBe(true);
});

it("knows a file's secret name on its own computer alone", async () => {
  const page = await openWindow("journal:a");
  // Another computer with the same host name, folder and file.
  await page.bind("other", "journal:b");
  const tab = page.edit("notes.txt", "for the other one");
  page.noteOldName("w", "notes.txt", ".env");
  page.keepEdits("other", [], [tab]);
  await stores("for the other one");
  // Now it says the same of its own, and what is stored of it goes.
  page.noteOldName("other", "notes.txt", ".env");
  await stores();
});
