import { describe, expect, it } from "vitest";
import type { ReinClient } from "@/lib/client/client";
import {
  mayAct,
  PR_ACTS,
  type PrAct,
  type PrNow,
  type PrReads,
  type ReadStamp,
  sameCommit,
  unknownHead,
} from "./reads";

const client = {} as ReinClient;
const A = "a".repeat(40);
const B = "b".repeat(40);
const now: PrNow = {
  client,
  front: client,
  account: "acct_1",
  subject: "acme/widget#7",
  era: 0,
  round: 1,
  doubt: false,
};
const stamp = (change: Partial<ReadStamp> = {}): ReadStamp => ({
  client,
  account: "acct_1",
  subject: "acme/widget#7",
  era: 0,
  round: 1,
  head: A,
  base: "main",
  baseSha: null,
  ...change,
});
const all = (change: PrReads = {}): PrReads => ({
  header: stamp(),
  actions: stamp(),
  diff: stamp(),
  checks: stamp({ base: null }),
  comments: stamp({ head: null }),
  tools: stamp({ base: null }),
  thread: stamp(),
  folder: stamp(),
  ...change,
});
const acts = ["decide", "review", "rerun", "reply", "comment", "start", "lines"] as const;

describe("what may be done with what was read", () => {
  it("allows everything once every part was read and agrees", () => {
    for (const act of acts) expect(mayAct(act, all(), now)).toBe(true);
  });

  it.each([
    ["another client", { client: {} as ReinClient }],
    ["another account", { account: "acct_2" }],
    ["another pull request", { subject: "acme/widget#8" }],
    ["before access was refused", { era: -1 }],
  ])("allows nothing when the header was read by or for %s", (_what, change) => {
    for (const act of acts) {
      expect(mayAct(act, all({ header: stamp(change) }), now)).toBe(false);
    }
  });

  it("never takes a remembered part for a read one", () => {
    const refused = (act: (typeof acts)[number], part: keyof PrReads) =>
      expect(mayAct(act, all({ [part]: null }), now)).toBe(false);
    for (const act of acts) refused(act, "header");
    refused("decide", "diff");
    refused("decide", "actions");
    refused("rerun", "checks");
    refused("reply", "comments");
    refused("start", "folder");
  });

  it("holds a decision over another commit's or another base's diff", () => {
    expect(mayAct("decide", all({ diff: stamp({ head: B }) }), now)).toBe(false);
    expect(mayAct("decide", all({ diff: stamp({ base: "next" }) }), now)).toBe(false);
    expect(
      mayAct("decide", all({ header: stamp({ baseSha: A }), diff: stamp({ baseSha: B }) }), now),
    ).toBe(false);
    // A base commit nobody named is not the one the header names, nor the other way round.
    for (const [header, diff] of [
      [A, null],
      [null, A],
    ] as const) {
      const reads = all({ header: stamp({ baseSha: header }), diff: stamp({ baseSha: diff }) });
      expect(mayAct("decide", reads, now)).toBe(false);
    }
    expect(
      mayAct("decide", all({ header: stamp({ baseSha: A }), diff: stamp({ baseSha: A }) }), now),
    ).toBe(true);
    // A diff that did not load is not on screen, so it shows nothing wrong.
    const { diff: _diff, ...without } = all();
    expect(mayAct("decide", without, now)).toBe(true);
    expect(mayAct("lines", without, now)).toBe(false);
  });

  it("merges nothing while not every review was read, and holds nothing else for it", () => {
    const partial = all({ header: stamp({ partialReviews: true }) });
    const merges: PrAct[] = ["merge", "mergeFromHeader"];
    for (const act of merges) {
      expect(mayAct(act, all(), now)).toBe(true);
      expect(mayAct(act, partial, now)).toBe(false);
    }
    for (const act of PR_ACTS.filter((act) => !merges.includes(act))) {
      expect(mayAct(act, partial, now), act).toBe(true);
    }
  });

  it("runs checks again only for the commit on screen", () => {
    expect(mayAct("rerun", all({ checks: stamp({ head: B, base: null }) }), now)).toBe(false);
  });

  it("takes nothing of an earlier round for a new one, though the commit is the same", () => {
    const later = { ...now, round: 2 };
    const header = stamp({ round: 2 });
    for (const [act, part] of [
      ["decide", "actions"],
      ["decide", "diff"],
      ["rerun", "checks"],
      ["review", "tools"],
      ["lines", "diff"],
    ] as const) {
      const fresh = Object.fromEntries(
        Object.entries(all()).map(([name, read]) => [name, read && { ...read, round: 2 }]),
      ) as PrReads;
      expect(mayAct(act, fresh, later)).toBe(true);
      expect(mayAct(act, { ...fresh, header, [part]: stamp() }, later)).toBe(false);
    }
  });

  it.each([
    ["the header's own read", { header: stamp({ forgeHead: B }) }],
    ["pushed checks", { checks: stamp({ head: B, base: null }) }],
    ["what the account can do", { actions: stamp({ head: B }) }],
    ["the review tools", { tools: stamp({ head: B, base: null }) }],
  ])("holds every decision once %s names a newer commit", (_what, change) => {
    for (const act of [
      "decide",
      "review",
      "rerun",
      "resolve",
      "start",
      "stack",
      "lines",
    ] as const) {
      expect(mayAct(act, all(change), now)).toBe(false);
    }
    // Words are not about a commit.
    expect(mayAct("reply", all(change), now)).toBe(true);
  });

  it("is not held by a part that is late: the header knew its commit and stood by its own", () => {
    const header = stamp({ passed: [B] });
    const late = all({ header, checks: stamp({ head: B, base: null }) });
    for (const act of ["decide", "review", "stack", "start", "lines"] as const) {
      expect(mayAct(act, late, now)).toBe(true);
    }
    // They are still another commit's checks, and still not news.
    expect(mayAct("rerun", late, now)).toBe(false);
    expect(unknownHead(late, now)).toBeNull();
    // What needs the part itself waits for it.
    expect(mayAct("review", all({ header, tools: stamp({ head: B }) }), now)).toBe(false);

    const C = "c".repeat(40);
    const news = all({ header, checks: stamp({ head: C, base: null }) });
    expect(unknownHead(news, now)).toBe(C);
    expect(mayAct("decide", news, now)).toBe(false);
    // The forge's own word is not outlived by anything.
    expect(mayAct("decide", all({ header: stamp({ forgeHead: B, passed: [B] }) }), now)).toBe(
      false,
    );
  });

  it("decides nothing in doubt or on the way to other commits, but still takes words", () => {
    for (const later of [{ doubt: true }, { round: 2 }]) {
      expect(mayAct("decide", all(), { ...now, ...later })).toBe(false);
      expect(mayAct("comment", all(), { ...now, ...later })).toBe(true);
    }
  });

  it("knows a shortened commit, and takes no missing one for a match", () => {
    expect(sameCommit(A, A.slice(0, 12))).toBe(true);
    expect(sameCommit(A, B.slice(0, 12))).toBe(false);
    expect(sameCommit(null, null)).toBe(false);
  });
});
