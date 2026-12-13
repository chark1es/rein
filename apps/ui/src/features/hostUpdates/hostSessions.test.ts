import { beforeEach, describe, expect, it, vi } from "vitest";

const made = vi.hoisted(() => ({
  clients: [] as Array<{ options: Record<string, unknown>; started: number; stopped: number }>,
}));

vi.mock("@/lib/client/client", () => ({
  ReinClient: class {
    started = 0;
    stopped = 0;
    constructor(readonly options: Record<string, unknown>) {
      made.clients.push(this);
    }
    start() {
      this.started += 1;
    }
    stop() {
      this.stopped += 1;
    }
    onReady() {
      return () => undefined;
    }
  },
}));
vi.mock("@/lib/client/secure", () => ({
  SecureTransport: class {},
  sideSessionKey: (machineId: string, purpose: string) => `${machineId}:${purpose}`,
}));
vi.mock("@/features/remote/active", () => ({ pathsFor: () => [] }));
vi.mock("@/features/remote/session", () => ({ mintRelayUrlFor: async () => null }));
vi.mock("@/features/remote/switchGate", () => ({ machineAdmitted: () => true }));
vi.mock("@/features/remote/remoteStore", () => ({
  remoteDescriptorFor: (machineId: string) => ({ machineId, daemonNoiseKey: "k" }),
  remoteUsesFixtures: () => false,
}));

import { liveSessions, SIDE_SESSION_TOPICS } from "./hostSessions";

beforeEach(() => {
  made.clients.length = 0;
});

describe("side sessions", () => {
  it("subscribe only to their machine's hosts topic, whatever they are for", () => {
    for (const purpose of ["probe", "update", "providers"] as const) {
      liveSessions.open("m-orion", purpose)?.close();
    }
    expect(made.clients).toHaveLength(3);
    for (const client of made.clients) {
      expect(client.options.topics).toEqual(["hosts"]);
      expect(client.started).toBe(1);
      expect(client.stopped).toBe(1);
    }
    expect(SIDE_SESSION_TOPICS).toEqual(["hosts"]);
  });
});
