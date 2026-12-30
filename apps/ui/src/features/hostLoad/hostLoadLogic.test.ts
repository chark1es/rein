import { describe, expect, it } from "vitest";
import type { HostLoad } from "@/gen";
import {
  changeDismissals,
  headline,
  hideLoad,
  type LoadDismissal,
  loadTargets,
  pruneDismissals,
  readDismissals,
  shownKinds,
  tomorrowMorning,
} from "./hostLoadLogic";

const NOW = new Date(2026, 11, 14, 15, 30).getTime();
const HOUR = 60 * 60 * 1000;

function load(patch: Partial<HostLoad>): HostLoad {
  return {
    memory: "none",
    disk: "none",
    cpu: "none",
    since: {},
    agents: [],
    agents_by: "memory",
    ...patch,
  };
}

const shortMemory = load({ memory: "elevated", since: { memory: "2026-12-14T15:00:00Z" } });

describe("shownKinds", () => {
  it("shows every problem, most actionable first", () => {
    const all = load({ cpu: "severe", memory: "elevated", disk: "elevated" });
    expect(shownKinds([], "local", all, NOW)).toEqual(["memory", "disk", "cpu"]);
    expect(shownKinds([], "local", load({}), NOW)).toEqual([]);
  });

  it("a hide until it clears lasts for that problem only", () => {
    const hidden = hideLoad(
      [],
      [{ machine: "local", load: shortMemory, kinds: ["memory"] }],
      "untilClear",
      NOW,
    );
    expect(hidden[0]?.until).toBeNull();
    expect(shownKinds(hidden, "local", shortMemory, NOW + 10 * HOUR)).toEqual([]);
    // It cleared and came back: a new problem, shown again.
    const again = load({ memory: "elevated", since: { memory: "2026-12-14T18:00:00Z" } });
    expect(shownKinds(hidden, "local", again, NOW + 10 * HOUR)).toEqual(["memory"]);
  });

  it("a worse level shows again, a better one stays hidden", () => {
    const hidden = hideLoad(
      [],
      [{ machine: "local", load: shortMemory, kinds: ["memory"] }],
      "hour",
      NOW,
    );
    const worse = { ...shortMemory, memory: "severe" as const };
    expect(shownKinds(hidden, "local", worse, NOW + 60_000)).toEqual(["memory"]);
    const severe = hideLoad(
      [],
      [{ machine: "local", load: worse, kinds: ["memory"] }],
      "hour",
      NOW,
    );
    expect(shownKinds(severe, "local", shortMemory, NOW + 60_000)).toEqual([]);
  });

  it("a hide is for one computer and one kind", () => {
    const hidden = hideLoad(
      [],
      [{ machine: "machine:a", load: shortMemory, kinds: ["memory"] }],
      "hour",
      NOW,
    );
    expect(shownKinds(hidden, "machine:b", shortMemory, NOW)).toEqual(["memory"]);
    const both = { ...shortMemory, disk: "elevated" as const };
    expect(shownKinds(hidden, "machine:a", both, NOW)).toEqual(["disk"]);
  });

  it("timed hides end on time", () => {
    const target = [{ machine: "local", load: shortMemory, kinds: ["memory" as const] }];
    const hour = hideLoad([], target, "hour", NOW);
    expect(shownKinds(hour, "local", shortMemory, NOW + HOUR - 1)).toEqual([]);
    expect(shownKinds(hour, "local", shortMemory, NOW + HOUR)).toEqual(["memory"]);
    const tomorrow = hideLoad([], target, "tomorrow", NOW);
    expect(tomorrow[0]?.until).toBe(tomorrowMorning(NOW));
    expect(new Date(tomorrowMorning(NOW)).getHours()).toBe(9);
    expect(new Date(tomorrowMorning(NOW)).getDate()).toBe(15);
  });

  it("without a date from the computer, until it clears falls back to an hour", () => {
    const undated = load({ memory: "elevated" });
    const hidden = hideLoad(
      [],
      [{ machine: "local", load: undated, kinds: ["memory"] }],
      "untilClear",
      NOW,
    );
    expect(hidden[0]?.until).toBe(NOW + HOUR);
  });
});

describe("hideLoad", () => {
  it("replaces a computer's earlier hide of the same kind and drops expired ones", () => {
    const old: LoadDismissal[] = [
      { machine: "local", kind: "memory", level: "elevated", since: null, until: NOW + 5 },
      { machine: "local", kind: "disk", level: "elevated", since: null, until: NOW - 1 },
    ];
    const next = hideLoad(
      old,
      [{ machine: "local", load: shortMemory, kinds: ["memory"] }],
      "hour",
      NOW,
    );
    expect(next).toHaveLength(1);
    expect(next[0]?.until).toBe(NOW + HOUR);
  });
});

describe("loadTargets and headline", () => {
  it("lists computers with something shown, worst first, titled by the worst", () => {
    const loads = {
      "machine:a": load({ disk: "elevated" }),
      "machine:b": load({ cpu: "severe", memory: "elevated" }),
      "machine:c": load({}),
    };
    const targets = loadTargets(loads, [], NOW);
    expect(targets.map((target) => target.machine)).toEqual(["machine:b", "machine:a"]);
    expect(headline(targets)).toEqual({ kind: "cpu", level: "severe" });
    expect(headline([])).toBeNull();
  });
});

describe("pruneDismissals", () => {
  it("ends a hide until it clears once that computer reports it cleared", () => {
    const hidden = hideLoad(
      [],
      [{ machine: "local", load: shortMemory, kinds: ["memory"] }],
      "untilClear",
      NOW,
    );
    expect(pruneDismissals(hidden, { local: shortMemory }, NOW)).toHaveLength(1);
    expect(pruneDismissals(hidden, { local: load({}) }, NOW)).toHaveLength(0);
    // A computer this device does not hear from keeps it.
    expect(pruneDismissals(hidden, {}, NOW)).toHaveLength(1);
  });
});

describe("storage", () => {
  it("reads back what it wrote and ignores anything malformed", () => {
    const store = new Map<string, string>();
    const storage = () => ({
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
      key: () => null,
      length: 0,
    });
    const hidden = hideLoad(
      [],
      [{ machine: "local", load: shortMemory, kinds: ["memory"] }],
      "hour",
      NOW,
    );
    changeDismissals(() => hidden, storage);
    expect(readDismissals(storage)).toEqual(hidden);
    store.set("rein.loadNotice.hidden", JSON.stringify([{ machine: 1 }, ...hidden]));
    expect(readDismissals(storage)).toEqual(hidden);
    store.set("rein.loadNotice.hidden", "{not json");
    expect(readDismissals(storage)).toEqual([]);
    const blocked = () => {
      throw new Error("blocked");
    };
    expect(readDismissals(blocked)).toEqual([]);
  });
});
