// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  addVerified,
  forgetVerifiedForTests,
  onVerifiedChange,
  reloadVerified,
  seedVerified,
  verifiedMachines,
} from "./verified";

/**
 * Two tabs of the same origin share one allowlist in storage. A tab that
 * read "never begun" before another tab began it must not seed over it: the
 * other tab may have claimed a computer since, whose code nobody compared.
 */

const VERIFIED_KEY = "rein.remote.verified";

/** What another tab writes: storage changes, this tab's copy does not. */
function otherTabWrites(value: unknown): void {
  window.localStorage.setItem(VERIFIED_KEY, JSON.stringify(value));
}

afterEach(() => {
  forgetVerifiedForTests();
});

describe("the allowlist across tabs", () => {
  it("is not seeded by a tab whose copy still says never begun", () => {
    forgetVerifiedForTests();
    expect(verifiedMachines()).toBeNull();

    // The other tab began it from its links, then claimed orion (not added).
    otherTabWrites({ deviceId: "phone", machines: { atlas: "k-atlas" } });

    // This tab's linked list, asked for after that claim, includes orion.
    seedVerified("phone", { atlas: "k-atlas", orion: "k-orion" });

    const stored = JSON.parse(window.localStorage.getItem(VERIFIED_KEY) ?? "null");
    expect(stored.machines).toEqual({ atlas: "k-atlas" });
    expect(verifiedMachines()?.machines.orion).toBeUndefined();
  });

  it("is not seeded while storage does not say whether it was begun", () => {
    otherTabWrites({ deviceId: "phone", machines: { atlas: "k-atlas" } });
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("the disk is busy");
    });
    expect(reloadVerified()).toBeNull();
    seedVerified("phone", { atlas: "k-atlas", orion: "k-orion" });
    expect(verifiedMachines()).toBeNull();
    busy.mockRestore();
    expect(verifiedMachines()?.machines).toEqual({ atlas: "k-atlas" });
  });

  it("keeps the other tab's additions when this tab adds a computer", () => {
    forgetVerifiedForTests();
    seedVerified("phone", { atlas: "k-atlas" });
    otherTabWrites({ deviceId: "phone", machines: { atlas: "k-atlas", buildbox: "k-build" } });

    addVerified("phone", "orion", "k-orion");

    expect(verifiedMachines()?.machines).toEqual({
      atlas: "k-atlas",
      buildbox: "k-build",
      orion: "k-orion",
    });
  });

  it("follows another tab's write as soon as storage reports it", () => {
    forgetVerifiedForTests();
    seedVerified("phone", { atlas: "k-atlas" });
    const seen: unknown[] = [];
    const stop = onVerifiedChange((value) => seen.push(value));

    // The other tab emptied it (this device was revoked there).
    otherTabWrites({ deviceId: null, machines: {} });
    window.dispatchEvent(new StorageEvent("storage", { key: VERIFIED_KEY }));
    stop();

    expect(verifiedMachines()).toEqual({ deviceId: null, machines: {} });
    expect(seen).toEqual([{ deviceId: null, machines: {} }]);
  });
});
