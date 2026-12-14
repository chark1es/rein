import { afterEach, describe, expect, it } from "vitest";
import type { HostLoad } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { scopedThreadId } from "@/lib/store/machines";
import {
  forgetHostLoad,
  formatSize,
  getHostLoads,
  loadCulprit,
  loadWarns,
  noteHostLoad,
  resetHostLoadsForTests,
  setHostLoad,
  wireHostLoad,
} from "./hostLoadStore";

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

const heavy = load({
  memory: "severe",
  agents: [{ thread_id: "t_big", harness: "claude_code", memory_bytes: 4 * 1024 ** 3 }],
});

afterEach(() => resetHostLoadsForTests());

describe("loadCulprit", () => {
  it("names a front row's agent and another computer's scoped row's agent", () => {
    const all = { local: heavy, "machine:b": heavy };
    expect(loadCulprit(all, "t_big", "local")?.memory_bytes).toBe(4 * 1024 ** 3);
    expect(loadCulprit(all, scopedThreadId("machine:b", "t_big"), "local")).not.toBeNull();
    expect(loadCulprit(all, "t_other", "local")).toBeNull();
    // A computer that only lacks disk space blames no agent.
    expect(
      loadCulprit({ local: { ...heavy, memory: "none", disk: "severe" } }, "t_big", "local"),
    ).toBeNull();
    expect(loadCulprit(all, "t_big", null)).toBeNull();
  });
});

describe("the store", () => {
  it("warns only while something is short, and forgets a computer on null", () => {
    expect(loadWarns(load({}))).toBe(false);
    expect(loadWarns(load({ cpu: "elevated" }))).toBe(true);
    setHostLoad("local", heavy);
    expect(getHostLoads().local).toBe(heavy);
    setHostLoad("local", null);
    expect(getHostLoads()).toEqual({});
  });

  it("keeps what each connection says, and forgets it when it goes offline", () => {
    const pushed = new Set<(load: HostLoad) => void>();
    const app = {
      onHostLoad: (listener: (load: HostLoad) => void) => pushed.add(listener),
    } as unknown as ReinClient;
    wireHostLoad(app, () => "machine:a");
    // The hello's, as the app's ready handler passes it.
    noteHostLoad(app, "machine:a", heavy);
    expect(getHostLoads()["machine:a"]).toBe(heavy);
    const calm = load({});
    for (const listener of pushed) listener(calm);
    expect(getHostLoads()["machine:a"]).toBe(calm);
    forgetHostLoad(app);
    expect(getHostLoads()).toEqual({});
    // An older daemon's hello says nothing.
    noteHostLoad(app, "machine:a", null);
    expect(getHostLoads()).toEqual({});
    // A connection that now speaks for another computer takes its word along.
    noteHostLoad(app, "machine:a", heavy);
    noteHostLoad(app, "local", calm);
    expect(Object.keys(getHostLoads())).toEqual(["local"]);
  });
});

describe("formatSize", () => {
  it("says gigabytes from one up and megabytes below", () => {
    expect(formatSize(4 * 1024 ** 3)).toMatch(/4\s?GB/);
    expect(formatSize(1.5 * 1024 ** 3)).toMatch(/1\.5\s?GB/);
    expect(formatSize(700 * 1024 ** 2)).toMatch(/700\s?MB/);
  });
});
