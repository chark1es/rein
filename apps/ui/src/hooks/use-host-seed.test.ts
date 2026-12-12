import { describe, expect, it } from "vitest";
import type { HostSummary, MachineSummary } from "@/gen";
import { machineSeed } from "@/lib/entities";
import { hostSeed } from "./use-host-seed";

const host: HostSummary = {
  host_id: "daemon",
  name: "atlas",
  platform: "linux",
  online: true,
  last_seen: "2026-01-01T00:00:00Z",
  harnesses: [],
  latency_ms: null,
  path: null,
  enabled: true,
};
const machine: MachineSummary = {
  id: "computer",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: null,
  addresses: [],
  hosts: [
    { id: "main", name: "atlas", kind: "host", distro: null, enabled: true },
    { id: "guest", name: "atlas", kind: "wsl", distro: "Ubuntu", enabled: true },
  ],
};

describe("host avatars", () => {
  it("matches the main machine and keeps a same-named WSL host distinct", () => {
    expect(hostSeed(host, [machine])).toBe(machineSeed("computer"));
    expect(hostSeed({ ...host, platform: "wsl:Ubuntu" }, [machine])).toBe(machineSeed("guest"));
  });
  it("keeps the daemon identity if the match is missing or ambiguous", () => {
    expect(hostSeed(host, [])).toBe(machineSeed("daemon"));
    expect(hostSeed(host, [machine, { ...machine, id: "other" }])).toBe(machineSeed("daemon"));
  });
});
