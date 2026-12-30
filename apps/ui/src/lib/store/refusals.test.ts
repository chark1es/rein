import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  endRefusals,
  expiredTargets,
  hostRefused,
  keptDataAccess,
  nextExpiry,
  noteAccepted,
  noteRefusal,
  onRefusalsChange,
  REFUSED_KEEP_MS,
  setKeptDataTarget,
} from "./refusals";

const ATLAS = "machine:atlas";
const about = { name: "atlas", host: "host_atlas" };

function memoryStorage() {
  const values = new Map<string, string>();
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    removeItem: (key: string) => void values.delete(key),
  };
}

beforeEach(() => {
  vi.stubGlobal("window", { localStorage: memoryStorage() });
});
afterEach(() => {
  endRefusals(() => true);
  setKeptDataTarget((computer) => computer);
  vi.unstubAllGlobals();
});

describe("what may be done with the data of a computer that refuses this device (ADR-297)", () => {
  it("hides at the first refusal, and deletes only after 7 days of refusals", () => {
    expect(keptDataAccess(ATLAS, 1_000)).toBe("use");
    noteRefusal(ATLAS, about, 1_000);
    expect(keptDataAccess(ATLAS, 1_000)).toBe("hide");
    expect(keptDataAccess("machine:orion", 1_000)).toBe("use");
    // More refusals do not start the clock again, nor does one end it.
    noteRefusal(ATLAS, about, 1_000 + REFUSED_KEEP_MS / 2);
    expect(nextExpiry(2_000)).toBe(1_000 + REFUSED_KEEP_MS);
    expect(keptDataAccess(ATLAS, 999 + REFUSED_KEEP_MS)).toBe("hide");
    expect(keptDataAccess(ATLAS, 1_000 + REFUSED_KEEP_MS)).toBe("delete");
    expect(expiredTargets(1_000 + REFUSED_KEEP_MS)).toEqual([ATLAS]);
  });

  it("starts over with one connection the computer accepts", () => {
    const heard = vi.fn();
    const stop = onRefusalsChange(heard);
    noteRefusal(ATLAS, about, 1_000);
    noteAccepted(ATLAS);
    expect(keptDataAccess(ATLAS, 1_000 + REFUSED_KEEP_MS)).toBe("use");
    noteRefusal(ATLAS, about, 5_000);
    expect(keptDataAccess(ATLAS, 1_000 + REFUSED_KEEP_MS)).toBe("hide");
    expect(heard).toHaveBeenCalledTimes(3);
    stop();
  });

  it("goes by what the data is kept under, so a new pairing is not the old one", () => {
    let pin = "paired:old";
    setKeptDataTarget(() => pin);
    noteRefusal("local", about, 1_000);
    expect(keptDataAccess("local", 1_000)).toBe("hide");
    pin = "paired:new";
    expect(keptDataAccess("local", 1_000)).toBe("use");
  });

  it("learns the computer's host later without moving the clock", () => {
    noteRefusal(ATLAS, { name: "atlas", host: null }, 1_000);
    expect(hostRefused("host_atlas")).toBe(false);
    noteRefusal(ATLAS, about, 9_000);
    expect(hostRefused("host_atlas")).toBe(true);
    expect(nextExpiry(2_000)).toBe(1_000 + REFUSED_KEEP_MS);
  });

  it("is remembered across a restart", async () => {
    noteRefusal(ATLAS, about, 1_000);
    vi.resetModules();
    const again = await import("./refusals");
    expect(again.keptDataAccess(ATLAS, 2_000)).toBe("hide");
    expect(again.refusalOf(ATLAS)).toEqual({ ...about, computer: ATLAS, since: 1_000 });
  });

  it("still hides where the browser refuses storage", () => {
    const refuse = () => {
      throw new Error("blocked");
    };
    vi.stubGlobal("window", {
      localStorage: { getItem: refuse, setItem: refuse, removeItem: refuse },
    });
    noteRefusal(ATLAS, about, 1_000);
    expect(keptDataAccess(ATLAS, 1_000)).toBe("hide");
    noteAccepted(ATLAS);
    expect(keptDataAccess(ATLAS, 1_000)).toBe("use");
  });
});
