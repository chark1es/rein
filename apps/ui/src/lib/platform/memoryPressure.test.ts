import { describe, expect, it } from "vitest";

import {
  MEMORY_PRESSURE_EVENT,
  MEMORY_RELEASE_SPACING_MS,
  watchMemoryPressure,
} from "./memoryPressure";

describe("memory pressure from the phone shell", () => {
  it("frees memory when the shell says so, at most once in a short while", () => {
    const target = new EventTarget() as unknown as Window;
    let clock = 1_000;
    let released = 0;
    const stop = watchMemoryPressure({
      window: target,
      release: () => {
        released += 1;
      },
      now: () => clock,
    });

    target.dispatchEvent(new Event(MEMORY_PRESSURE_EVENT));
    expect(released).toBe(1);
    // Android sends several levels in a row: one release is enough.
    clock += MEMORY_RELEASE_SPACING_MS - 1;
    target.dispatchEvent(new Event(MEMORY_PRESSURE_EVENT));
    expect(released).toBe(1);
    clock += 1;
    target.dispatchEvent(new Event(MEMORY_PRESSURE_EVENT));
    expect(released).toBe(2);

    stop();
    clock += MEMORY_RELEASE_SPACING_MS;
    target.dispatchEvent(new Event(MEMORY_PRESSURE_EVENT));
    expect(released).toBe(2);
  });
});
