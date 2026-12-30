// biome-ignore-all lint/suspicious/noTemplateCurlyInString: these are pieces of source code to look for.
/**
 * Two computers can have the same host name, the same folders and, after a restore,
 * the same threads (ADR-321, ADR-323). So what a page keeps in memory about one of them
 * is kept under a key that names its computer too: `threadKey` and `ownedKey`
 * (`pageOwner.ts`), or `createFrontState` for what is only shown of the one in front.
 *
 * This finds new code that does not:
 *
 * - a module-level `Map` or `Set` asked by a bare thread, host or folder;
 * - a key put together from a host and a thread or folder, and nothing else;
 * - a `scope` made of them, which decides whose box a recording goes to.
 *
 * It reads names, so it does not see a bare id that went through a variable called
 * `key`, nor a plain object in a store. Where a hit is right as it is, it is listed in
 * `FINE` with the reason.
 */
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, it } from "vitest";

const SRC = resolve(__dirname, "../..");

/** `file: what was found`, and why it cannot be another computer's. */
const FINE: Record<string, string> = {
  "features/forge/threadLinks.ts: listeners(threadId)": "only says to read again",
  "features/issues/threadLinks.ts: listeners(threadId)": "only says to read again",
  "features/remote/remoteStore.ts: pendingSwitches(hostId)": "the relay's id, one per computer",
  "features/attachments/use-attachments.ts: draftsByThread(threadId)": "a tray key, with its owner",
  "features/sideChats/SideChatPanel.tsx: scope=`${threadId}/${turn.id}`":
    "which tool rows are open",
  "features/ide/reviewComments.ts: byThread(threadId)": "its own thread key, with the computer",
  "lib/store/appStore.ts: visitsInFlight(threadId)": "emptied for another computer in front",
  "lib/store/appStore.ts: startedAs(route.threadId)": "ids of starts, made up here",
  "lib/store/appStore.ts: savedLogLookups(threadId)": "emptied for another computer in front",
  "lib/store/appStore.ts: tailEpochs(threadId)": "only compared within one view of the front",
  "lib/store/appStore.ts: earlierReads(threadId)": "only compared within one view of the front",
  "lib/store/appStore.ts: recovering(threadId)": "makes replies wait a moment longer, no more",
  "lib/store/streamPlaces.ts: `${host}\\u0000${threadId}`": "emptied for another computer in front",
  "lib/client/fsWatch.ts: `${host}\\u0000${workspace}`": "what tests are told, not a key",
};

const ID = String.raw`(?:[\w.?!]*\b)?(?:threadId|thread_id|hostId|host_id|host|workspace|workspace_path|cwd)`;
const WITH_ID = `\`[^\`\\n]*\\$\\{${ID}\\}[^\`\\n]*\``;

function found(source: string): string[] {
  const hits: string[] = [];
  const kept = /^(?:export )?(?:const|let) (\w+)(?:: [^=\n]+)? =\s+new (?:Map|Set)\b/gm;
  for (const [, name] of source.matchAll(kept)) {
    const asked = `(?<![\\w.])${name}\\s*\\.(?:get|set|has|add|delete)\\(\\s*(${ID}|${WITH_ID})\\s*[,)]`;
    for (const [, key] of source.matchAll(new RegExp(asked, "g"))) hits.push(`${name}(${key})`);
  }
  const joined = `\`[^\`\\n]*\\$\\{${ID}\\}[^\`\\n]*\\$\\{${ID}\\}[^\`\\n]*\``;
  // Words for the person are joined of such parts too; a key has no space in it.
  for (const [key] of source.matchAll(new RegExp(joined, "g"))) if (!/\s/.test(key)) hits.push(key);
  const scope = `\\bscope=\\{(${ID}|${WITH_ID})\\}`;
  for (const [, key] of source.matchAll(new RegExp(scope, "g"))) hits.push(`scope=${key}`);
  return hits;
}

it("sees what it looks for", () => {
  const bad = [
    "const seen = new Map<string, number>();",
    "seen.get(thread.thread_id);",
    "seen.set(`${threadId}:draft`, 1);",
    "const key = `${summary.host}/${summary.thread_id}`;",
    "<DictationButton scope={`${host}/new`} />",
  ].join("\n");
  expect(found(bad)).toEqual([
    "seen(thread.thread_id)",
    "seen(`${threadId}:draft`)",
    "`${summary.host}/${summary.thread_id}`",
    "scope=`${host}/new`",
  ]);
  expect(found("const seen = new Map();\nseen.get(threadKey(threadId));")).toEqual([]);
});

it("everything a page keeps about a thread, a host or a folder names its computer", () => {
  const all = readdirSync(SRC, { recursive: true, encoding: "utf8" })
    .map((file) => file.replaceAll("\\", "/"))
    .filter(
      (file) => /\.tsx?$/.test(file) && !/\.test\.|^(?:test|gen|mock)\/|\/mock\w*\.ts$/.test(file),
    )
    .flatMap((file) =>
      found(readFileSync(join(SRC, file), "utf8")).map((hit) => `${file}: ${hit}`),
    );
  const hits = [...new Set(all)];
  expect(hits.filter((hit) => !(hit in FINE))).toEqual([]);
  // One that is gone leaves the list too.
  expect(Object.keys(FINE).filter((hit) => !hits.includes(hit))).toEqual([]);
});
