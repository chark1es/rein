import { afterEach, describe, expect, it } from "vitest";
import type { HostLoad } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";
import { scopedThreadId } from "@/lib/store/machines";
import {
  formatSize,
  getHostLoads,
  loadCulprit,
  loadWarns,
  resetHostLoadsForTests,
  setHostLoad,
  wireHostLoad,
} from "./hostLoadStore";

function load(patch: Partial<HostLoad>): HostLoad {
  return { memory: "none", disk: "none", cpu: "none", since: {}, agents: [], ...patch };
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

  it("follows a connection's hello and pushes, and forgets it when it goes offline", () => {
    const ready = new Set<(info: ReadyInfo) => void>();
    const pushed = new Set<(load: HostLoad) => void>();
    const status = new Set<(state: ConnectionSnapshot) => void>();
    const app = {
      onReady: (listener: (info: ReadyInfo) => void) => ready.add(listener),
      onHostLoad: (listener: (load: HostLoad) => void) => pushed.add(listener),
      onStatus: (listener: (state: ConnectionSnapshot) => void) => status.add(listener),
    } as unknown as ReinClient;
    wireHostLoad(app, () => "machine:a");
    for (const listener of ready) listener({ hostLoad: heavy } as ReadyInfo);
    expect(getHostLoads()["machine:a"]).toBe(heavy);
    const calm = load({});
    for (const listener of pushed) listener(calm);
    expect(getHostLoads()["machine:a"]).toBe(calm);
    for (const listener of status) listener({ status: "offline" } as ConnectionSnapshot);
    expect(getHostLoads()).toEqual({});
    // An older daemon's hello says nothing.
    for (const listener of ready) listener({ hostLoad: null } as unknown as ReadyInfo);
    expect(getHostLoads()).toEqual({});
  });
});

describe("formatSize", () => {
  it("says gigabytes from one up and megabytes below", () => {
    expect(formatSize(4 * 1024 ** 3)).toMatch(/4\s?GB/);
    expect(formatSize(1.5 * 1024 ** 3)).toMatch(/1\.5\s?GB/);
    expect(formatSize(700 * 1024 ** 2)).toMatch(/700\s?MB/);
  });
});
