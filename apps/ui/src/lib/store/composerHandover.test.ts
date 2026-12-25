import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import { readThreadDraft, writeThreadDraft } from "@/lib/drafts";
import { showComposer } from "@/lib/shownComposers";
import { appendToComposer, consumeComposerRestore, getState, store } from "@/lib/store/appStore";

const initial = getState();

beforeEach(() => {
  store.setState({
    ...initial,
    threads: {
      t1: { thread_id: "t1", host: "host_a", title: "One" } as unknown as ThreadSummary,
      t2: { thread_id: "t2", host: "host_a", title: "Two" } as unknown as ThreadSummary,
    },
  });
});
afterEach(() => {
  store.setState(initial);
  for (const thread of ["t1", "t2"]) writeThreadDraft("host_a", thread, "");
});

describe("words added to a thread (ADR-260)", () => {
  it("are in its draft at once while no composer shows it, one below the other", () => {
    writeThreadDraft("host_a", "t1", "typed");
    appendToComposer("t1", "first selection");
    appendToComposer("t1", "second selection");
    expect(readThreadDraft("host_a", "t1")).toBe("typed\n\nfirst selection\n\nsecond selection");
    expect(getState().ui.composerRestores).toEqual([]);
  });

  it("wait for the composer on screen, and none replaces another", () => {
    const hide = showComposer("host_a", "t1");
    appendToComposer("t1", "first");
    appendToComposer("t1", "second");
    // Another thread is not the one on screen.
    appendToComposer("t2", "elsewhere");
    expect(getState().ui.composerRestores.map(({ prompt }) => prompt)).toEqual(["first", "second"]);
    expect(readThreadDraft("host_a", "t1")).toBe("");
    expect(readThreadDraft("host_a", "t2")).toBe("elsewhere");
    consumeComposerRestore(getState().ui.composerRestores[0]?.token ?? 0);
    expect(getState().ui.composerRestores.map(({ prompt }) => prompt)).toEqual(["second"]);
    hide();
  });
});
