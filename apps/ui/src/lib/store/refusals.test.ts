import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  endRefusals,
  expiredTargets,
  forgetRefusal,
  hostRefused,
  keptDataAccess,
  LEFT_KEEP_MS,
  nextExpiry,
  noteAccepted,
  noteLeft,
  noteRefusal,
  onRefusalsChange,
  REFUSED_KEEP_MS,
  refusalOf,
  refuses,
  setKeptDataTarget,
  setKnownComputers,
  setSignedOutElsewhere,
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

  it("goes on for itself in a tab whose account another tab signed out", () => {
    let isOut = false;
    setSignedOutElsewhere(() => isOut);
    const { localStorage } = window;
    noteRefusal(ATLAS, about);
    // The other tab clears the list for the next account.
    isOut = true;
    localStorage.removeItem("rein.refused.computers");
    expect(refuses(ATLAS)).toBe(true);
    noteRefusal("machine:orion", { name: "orion", host: null });
    expect(refuses("machine:orion")).toBe(true);
    noteAccepted(ATLAS);
    expect(refuses(ATLAS)).toBe(false);
    expect(localStorage.getItem("rein.refused.computers")).toBeNull();
    // Somebody signs in here: the stored list is this tab's again.
    isOut = false;
    expect(refuses("machine:orion")).toBe(false);
    setSignedOutElsewhere(() => false);
  });

  it("stores nothing after that which storage had refused before", () => {
    let isOut = false;
    setSignedOutElsewhere(() => isOut);
    const { localStorage } = window;
    const setItem = vi.spyOn(localStorage, "setItem").mockImplementation(() => {
      throw new Error("full");
    });
    noteRefusal(ATLAS, about);
    isOut = true;
    expect(refuses(ATLAS)).toBe(true);
    setItem.mockRestore();
    isOut = false;
    expect(refuses(ATLAS)).toBe(false);
    expect(localStorage.getItem("rein.refused.computers")).toBeNull();
    setSignedOutElsewhere(() => false);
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

  it("ends when its data goes, also when storage could not be read at that moment", () => {
    noteRefusal(ATLAS, about, 1_000);
    const { localStorage } = window;
    const busy = () => {
      throw new Error("the disk is busy");
    };
    vi.stubGlobal("window", { localStorage: { ...localStorage, getItem: busy } });
    forgetRefusal(ATLAS);
    vi.stubGlobal("window", { localStorage });
    // The next look makes that change on what is stored.
    expect(keptDataAccess(ATLAS, 1_000)).toBe("use");
    expect(localStorage.getItem("rein.refused.computers")).toBeNull();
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

describe("a computer that left the account by somebody else's hand (ADR-309)", () => {
  const NOVA = "machine:nova";
  const nova = { target: NOVA, name: "nova", host: "host_nova" };
  const listed =
    (...targets: string[]) =>
    (target: string) =>
      target.startsWith("machine:") && !targets.includes(target);
  afterEach(() => setKnownComputers(() => []));

  it("is named with its host from then on, and used again once it is back", () => {
    setKnownComputers(() => [nova, { target: "paired:key", name: "mine", host: null }]);
    noteLeft(listed(NOVA), [], 1_000);
    expect(refusalOf(NOVA)).toBeNull();
    noteLeft(listed(), [], 2_000);
    // Known by its record from here on, not by the list of connected ones.
    setKnownComputers(() => []);
    noteLeft(listed(), [], 3_000);
    expect(refusalOf(NOVA)).toMatchObject({ name: "nova", host: "host_nova", left: true });
    expect(refusalOf("paired:key")).toBeNull();
    // What came from it goes at once, and its words by their own age.
    expect(keptDataAccess(NOVA, 3_000)).toBe("delete");
    expect([refuses(NOVA), hostRefused("host_nova")]).toEqual([false, false]);
    noteLeft(listed(NOVA), [], 4_000);
    expect(keptDataAccess(NOVA, 4_000)).toBe("use");
  });

  it("is told apart from one that refused, and forgotten after 30 days", () => {
    noteRefusal(ATLAS, about, 1_000);
    noteLeft(listed(), [], 2_000);
    expect(refusalOf(ATLAS)).toMatchObject({ name: "atlas", left: true, since: 2_000 });
    // A last refusal of it does not change the reason.
    noteRefusal(ATLAS, { name: "", host: null }, 3_000);
    expect(refusalOf(ATLAS)?.left).toBe(true);
    expect(nextExpiry(3_000)).toBeNull();
    noteLeft(listed(), [], 2_000 + LEFT_KEEP_MS);
    expect(refusalOf(ATLAS)).toBeNull();
  });

  it("is named by the words left of it when nothing else knows it", () => {
    noteLeft(listed(), [{ target: NOVA, name: "nova", host: null }], 1_000);
    expect(refusalOf(NOVA)).toMatchObject({ name: "nova", left: true });
  });
});
