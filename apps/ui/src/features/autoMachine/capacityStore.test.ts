// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MachineCapacity } from "@/gen";

const app = vi.hoisted(() => ({
  status: {} as Record<string, string>,
  clients: {} as Record<string, { request: ReturnType<typeof vi.fn> } | null>,
  ready: null as (() => void) | null,
}));

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: () => Object.keys(app.status),
  sliceFor: (key: string) => ({ connection: { status: app.status[key] } }),
  clientFor: (key: string) => app.clients[key] ?? null,
  onMachineReady: (listener: () => void) => {
    app.ready = listener;
    return () => {
      app.ready = null;
    };
  },
}));

import { resetHostLoadsForTests, setHostLoad } from "../hostLoad/hostLoadStore";
import {
  capacityOf,
  REFRESH_MS,
  resetCapacitiesForTests,
  STALE_MS,
  startCapacitySync,
} from "./capacityStore";
import { chooseByRoom } from "./choose";
import {
  coerceAutoMachine,
  reloadAutoMachineForTests,
  setAutomaticMachine,
  setMachinePreference,
} from "./settings";

const GIB = 1024 ** 3;
const MAC = "local";
const STUDIO = "machine:studio";

function connect(key: string, memoryGib: number, answers = true): void {
  const capacity: MachineCapacity = {
    age_ms: 0,
    memory: "none",
    disk: "none",
    cpu: "none",
    memory_available_bytes: memoryGib * GIB,
    cpu_cores: 16,
    cpu_idle: 1,
  };
  app.status[key] = "online";
  app.clients[key] = { request: vi.fn(async () => ({ type: "machine_capacity", capacity })) };
  setHostLoad(key, {
    memory: "none",
    disk: "none",
    cpu: "none",
    since: {},
    agents: [],
    agents_by: "memory",
    ...(answers ? { answers_capacity: true } : {}),
  });
}

const folders = [
  { machine: MAC, path: "/Users/me/api" },
  { machine: STUDIO, path: "/home/me/api" },
  { machine: STUDIO, path: "/home/me/old/api" },
];
const usual = folders[0] ?? null;
const chosen = () => chooseByRoom(folders, usual)?.path;

beforeEach(() => {
  vi.useFakeTimers();
  window.localStorage.clear();
  reloadAutoMachineForTests();
  resetHostLoadsForTests();
  app.status = {};
  app.clients = {};
  connect(MAC, 2);
  connect(STUDIO, 40);
});

afterEach(() => {
  resetCapacitiesForTests();
  vi.useRealTimers();
});

describe("the automatic choice", () => {
  it("asks no computer and changes nothing until it is turned on", async () => {
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(REFRESH_MS * 3);
    expect(app.clients[MAC]?.request).not.toHaveBeenCalled();
    expect(chosen()).toBe("/Users/me/api");

    setAutomaticMachine(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(app.clients[STUDIO]?.request).toHaveBeenCalledWith({ type: "get_machine_capacity" });
    expect(chosen()).toBe("/home/me/api");

    // Off again: what was said is forgotten and nobody is asked.
    setAutomaticMachine(false);
    expect(capacityOf(STUDIO)).toBeNull();
    await vi.advanceTimersByTimeAsync(REFRESH_MS * 2);
    expect(app.clients[STUDIO]?.request).toHaveBeenCalledOnce();
  });

  it("never sends the request to a daemon that cannot parse it", async () => {
    connect(STUDIO, 40, false);
    setAutomaticMachine(true);
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(0);
    expect(app.clients[STUDIO]?.request).not.toHaveBeenCalled();
    expect(app.clients[MAC]?.request).toHaveBeenCalled();
  });

  it("falls back to the usual computer once the answers are old", async () => {
    setAutomaticMachine(true);
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(0);
    expect(chosen()).toBe("/home/me/api");
    for (const key of [MAC, STUDIO]) {
      app.clients[key]?.request.mockRejectedValue(new Error("no answer"));
    }
    await vi.advanceTimersByTimeAsync(STALE_MS + 1);
    expect(capacityOf(STUDIO)).toBeNull();
    expect(chosen()).toBe("/Users/me/api");
  });

  it("does not use what an earlier connection said, or an offline computer", async () => {
    setAutomaticMachine(true);
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(0);
    app.status[STUDIO] = "offline";
    expect(chosen()).toBe("/Users/me/api");
    app.status[STUDIO] = "online";
    app.clients[STUDIO] = { request: vi.fn() };
    expect(capacityOf(STUDIO)).toBeNull();
  });

  it("asks again as soon as a computer connects", async () => {
    setAutomaticMachine(true);
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(0);
    app.ready?.();
    await vi.advanceTimersByTimeAsync(0);
    expect(app.clients[STUDIO]?.request).toHaveBeenCalledTimes(2);
  });

  it("leaves a manual-only computer to the person", async () => {
    setAutomaticMachine(true);
    setMachinePreference(STUDIO, "manual");
    startCapacitySync();
    await vi.advanceTimersByTimeAsync(0);
    expect(chosen()).toBe("/Users/me/api");
    // With every computer manual-only, the last one used stays the choice.
    setMachinePreference(MAC, "manual");
    expect(chosen()).toBe("/Users/me/api");
    // The usual one is manual-only: the other takes it.
    setMachinePreference(STUDIO, "normal");
    expect(chosen()).toBe("/home/me/api");
  });
});

describe("stored settings", () => {
  it("reads anything malformed as off and normal", () => {
    const off = { automatic: false, machines: {} };
    for (const value of [null, "on", { automatic: "yes" }, { machines: ["prefer"] }]) {
      expect(coerceAutoMachine(value)).toEqual(off);
    }
    expect(
      coerceAutoMachine({ automatic: true, machines: { a: "prefer", b: "never", c: "manual" } }),
    ).toEqual({ automatic: true, machines: { a: "prefer", c: "manual" } });
  });
});
