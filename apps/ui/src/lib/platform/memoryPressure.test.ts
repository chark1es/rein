import { describe, expect, it } from "vitest";

import {
  MEMORY_PRESSURE_EVENT,
  MEMORY_RELEASE_SPACING_MS,
  MEMORY_TRIM_EVENT,
  watchMemoryPressure,
} from "./memoryPressure";

function watch() {
  const target = new EventTarget() as unknown as Window;
  const calls: string[] = [];
  const clock = { now: 1_000 };
  const stop = watchMemoryPressure({
    window: target,
    release: () => calls.push("release"),
    trim: () => calls.push("trim"),
    now: () => clock.now,
  });
  const send = (name: string) => target.dispatchEvent(new Event(name));
  return { calls, clock, stop, send };
}

describe("memory pressure from the phone shell", () => {
  it("frees memory when the shell says so, at most once in a short while", () => {
    const { calls, clock, stop, send } = watch();
    send(MEMORY_PRESSURE_EVENT);
    expect(calls).toEqual(["release"]);
    // Android sends several levels in a row: one release is enough.
    clock.now += MEMORY_RELEASE_SPACING_MS - 1;
    send(MEMORY_PRESSURE_EVENT);
    expect(calls).toEqual(["release"]);
    clock.now += 1;
    send(MEMORY_PRESSURE_EVENT);
    expect(calls).toEqual(["release", "release"]);

    stop();
    clock.now += MEMORY_RELEASE_SPACING_MS;
    send(MEMORY_PRESSURE_EVENT);
    send(MEMORY_TRIM_EVENT);
    expect(calls).toEqual(["release", "release"]);
  });

  it("only trims on a trip to the background, and a trim never holds back a release", () => {
    const { calls, clock, send } = watch();
    send(MEMORY_TRIM_EVENT);
    expect(calls).toEqual(["trim"]);
    // Real pressure right after still releases everything.
    clock.now += 1;
    send(MEMORY_PRESSURE_EVENT);
    expect(calls).toEqual(["trim", "release"]);
    // A trim right after a release frees nothing more.
    clock.now += 1;
    send(MEMORY_TRIM_EVENT);
    expect(calls).toEqual(["trim", "release"]);
    clock.now += MEMORY_RELEASE_SPACING_MS;
    send(MEMORY_TRIM_EVENT);
    expect(calls).toEqual(["trim", "release", "trim"]);
  });
});
