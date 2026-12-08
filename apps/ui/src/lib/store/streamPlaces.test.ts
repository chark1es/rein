import { afterEach, describe, expect, it } from "vitest";

import {
  forgetStreamPlaces,
  placesGeneration,
  recallPlace,
  rememberPlace,
  restoredOffset,
  type StreamPlace,
} from "./streamPlaces";

const layout = { paddingStart: 28, paddingEnd: 20, estimate: 160 };

function place(overrides: Partial<StreamPlace> = {}): StreamPlace {
  return {
    atBottom: false,
    anchorKey: "t2",
    anchorDelta: 30,
    focusTurn: 2,
    measurements: [],
    ...overrides,
  };
}

afterEach(() => forgetStreamPlaces());

describe("stream places (ADR-114)", () => {
  it("keeps a place per computer and thread", () => {
    rememberPlace("host_1", "a", place());
    expect(recallPlace("host_1", "a")).toMatchObject({ anchorKey: "t2" });
    expect(recallPlace("host_2", "a")).toBeUndefined();
    forgetStreamPlaces();
    expect(recallPlace("host_1", "a")).toBeUndefined();
  });

  it("never saves a place from a stream mounted before the places were forgotten", () => {
    const mountedIn = placesGeneration();
    // The person switches computers while the stream is still mounted; the
    // stream unmounts afterwards and tries to save where it was.
    forgetStreamPlaces();
    rememberPlace("host_1", "a", place(), mountedIn);
    expect(recallPlace("host_1", "a")).toBeUndefined();
    // A stream mounted after the switch saves as usual.
    rememberPlace("host_1", "a", place(), placesGeneration());
    expect(recallPlace("host_1", "a")).toMatchObject({ anchorKey: "t2" });
  });

  it("puts the anchor row back at the top, using measured heights", () => {
    const measurements = [{ key: "t0", size: 400 }] as StreamPlace["measurements"];
    expect(restoredOffset(["t0", "t1", "t2", "t3"], place({ measurements }), layout)).toBe(
      28 + 400 + 160 + 30,
    );
  });

  it("opens at the end when the reader was there or the anchor is gone", () => {
    expect(restoredOffset(["t0", "t1", "t2"], place({ atBottom: true }), layout)).toBeNull();
    expect(restoredOffset(["t0", "t1"], place(), layout)).toBeNull();
    expect(restoredOffset(["t2"], undefined, layout)).toBeNull();
  });

  it("never lands past the anchor row or the end of the rows", () => {
    // A row that was taller last time keeps the offset inside it.
    expect(restoredOffset(["t2"], place({ anchorDelta: 9_000 }), layout)).toBe(28 + 160);
    expect(restoredOffset(["t2"], place({ anchorDelta: -50 }), layout)).toBe(28);
  });
});
