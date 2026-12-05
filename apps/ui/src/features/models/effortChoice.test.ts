// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { keptEffort, useEffortChoice } from "./effortChoice";

describe("new-thread thinking level", () => {
  it("keeps a level that is still offered and otherwise returns to none", () => {
    expect(keptEffort("high", ["low", "high"])).toBe("high");
    expect(keptEffort("max", ["low", "high"])).toBeNull();
    expect(keptEffort(null, [])).toBeNull();
    // The daemon matches levels case-insensitively; so does the picker.
    expect(keptEffort("HIGH", ["low", "high"])).toBe("high");
  });

  it("follows the offered levels as the model changes", () => {
    const { result, rerender } = renderHook(({ efforts }) => useEffortChoice(efforts), {
      initialProps: { efforts: ["low", "high", "max"] },
    });
    expect(result.current[0]).toBeNull();

    act(() => result.current[1]("high"));
    expect(result.current[0]).toBe("high");

    // Another model that still offers it keeps the choice.
    rerender({ efforts: ["high"] });
    expect(result.current[0]).toBe("high");

    // One that does not returns to none, and stays there.
    rerender({ efforts: ["low"] });
    expect(result.current[0]).toBeNull();
    rerender({ efforts: ["low", "high"] });
    expect(result.current[0]).toBeNull();
  });

  it("starts on the model's reported default level, and on a new model's", () => {
    const { result, rerender } = renderHook(
      ({ efforts, preferred }) => useEffortChoice(efforts, preferred),
      {
        initialProps: { efforts: ["low", "medium", "high"], preferred: "medium" as string | null },
      },
    );
    expect(result.current[0]).toBe("medium");
    // Shown, not chosen: a form leaves it to the harness.
    expect(result.current[2]).toBe(false);

    act(() => result.current[1]("high"));
    expect(result.current[0]).toBe("high");
    expect(result.current[2]).toBe(true);

    // A model that drops the choice starts on its own default.
    rerender({ efforts: ["low", "xhigh"], preferred: "xhigh" });
    expect(result.current[0]).toBe("xhigh");

    // A default the model does not offer is no choice.
    rerender({ efforts: ["low"], preferred: "medium" });
    expect(result.current[0]).toBeNull();
  });

  it("can pick a level literally named default", () => {
    const { result } = renderHook(() => useEffortChoice(["default", "high"]));
    act(() => result.current[1]("default"));
    expect(result.current[0]).toBe("default");
  });
});
