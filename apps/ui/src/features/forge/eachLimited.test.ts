import { describe, expect, it } from "vitest";
import { eachLimited } from "./eachLimited";

/** Work that ends when the test says so. */
function held() {
  const waiting = new Map<number, () => void>();
  return {
    started: () => [...waiting.keys()],
    run: (item: number) => new Promise<void>((resolve) => waiting.set(item, resolve)),
    end: async (item: number) => {
      waiting.get(item)?.();
      await Promise.resolve();
      await Promise.resolve();
    },
  };
}

describe("eachLimited", () => {
  it("never runs more than the limit, and starts the next as soon as one ends", async () => {
    const work = held();
    void eachLimited([1, 2, 3, 4, 5, 6], 4, work.run, () => false);
    expect(work.started()).toEqual([1, 2, 3, 4]);
    await work.end(3);
    expect(work.started()).toEqual([1, 2, 3, 4, 5]);
  });

  it("starts nothing more once it was stopped", async () => {
    const work = held();
    let stopped = false;
    const done = eachLimited([1, 2, 3], 1, work.run, () => stopped);
    stopped = true;
    await work.end(1);
    await done;
    expect(work.started()).toEqual([1]);
  });
});
