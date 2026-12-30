import { afterEach, describe, expect, it } from "vitest";
import { inTurn, inTurnOneByOne, resetThreadTurnsForTests } from "./threadTurns";

afterEach(resetThreadTurnsForTests);
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

/** Runs that end when the test says so. */
function runs() {
  const started: string[] = [];
  const ends = new Map<string, { ok: () => void; fail: () => void }>();
  const run = (name: string) => () =>
    new Promise<void>((resolve, reject) => {
      started.push(name);
      ends.set(name, { ok: resolve, fail: () => reject(new Error(name)) });
    });
  return {
    started,
    run,
    end: (name: string) => ends.get(name)?.ok(),
    fail: (name: string) => ends.get(name)?.fail(),
  };
}

describe("inTurn", () => {
  it("starts at once when nothing is ahead, and in the order of the presses otherwise", async () => {
    const { started, run, end, fail } = runs();
    const first = inTurn(["a"], run("first"));
    void inTurn(["a"], run("second"));
    void inTurn(["b"], run("other"));
    void inTurn(["a"], run("third"));
    expect(started).toEqual(["first", "other"]);
    fail("first");
    await expect(first).rejects.toThrow("first");
    await flush();
    // A failure holds up nothing behind it.
    expect(started).toEqual(["first", "other", "second"]);
    end("second");
    await flush();
    expect(started).toEqual(["first", "other", "second", "third"]);
  });

  it("waits for every thread it changes, and those wait for it", async () => {
    const { started, run, end } = runs();
    void inTurn(["a"], run("a"));
    void inTurn(["b"], run("b"));
    void inTurn(["a", "b"], run("both"));
    void inTurn(["b"], run("b again"));
    end("a");
    await flush();
    expect(started).toEqual(["a", "b"]);
    end("b");
    await flush();
    expect(started).toEqual(["a", "b", "both"]);
    end("both");
    await flush();
    expect(started).toEqual(["a", "b", "both", "b again"]);
  });
});

describe("inTurnOneByOne", () => {
  it("keeps the place of an entry it has not come to yet", async () => {
    const { started, run, end } = runs();
    void inTurnOneByOne(
      ["a", "b"],
      (thread) => [thread],
      (thread) => run(thread)(),
    );
    void inTurn(["b"], run("pressed later"));
    expect(started).toEqual(["a"]);
    end("a");
    await flush();
    expect(started).toEqual(["a", "b"]);
    end("b");
    await flush();
    expect(started).toEqual(["a", "b", "pressed later"]);
  });
});
