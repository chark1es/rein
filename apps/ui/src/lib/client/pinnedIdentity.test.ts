import { beforeEach, describe, expect, it, vi } from "vitest";

/**
 * A direct pairing's identity for saved threads (ADR-094): the pinned daemon
 * key, trusted only when no new pairing is waiting to replace it, and
 * forgetting the pairing forgets what was saved from that daemon.
 */

const secrets = vi.hoisted(() => {
  const store = new Map<string, string>();
  return {
    store,
    getSecret: async (key: string) => store.get(key) ?? null,
    peekSecret: (key: string) => store.get(key) ?? null,
    setSecret: async (key: string, value: string) => {
      store.set(key, value);
    },
    deleteSecret: async (key: string) => {
      store.delete(key);
    },
    forgetSecret: (key: string) => {
      store.delete(key);
    },
  };
});

const forgotten = vi.hoisted(() => [] as string[]);

vi.mock("@/lib/platform/secrets", () => ({
  getSecret: secrets.getSecret,
  getSecretStrict: secrets.getSecret,
  peekSecret: secrets.peekSecret,
  setSecret: secrets.setSecret,
  deleteSecret: secrets.deleteSecret,
  forgetSecret: secrets.forgetSecret,
  onSecretNotSaved: () => () => undefined,
  onSecretSaved: () => () => undefined,
}));

vi.mock("@/lib/store/cache/instance", () => ({
  leaveReplacedPairing: async (target: string) => {
    forgotten.push(target);
  },
}));

import { forgetDirectPairing, notePinReplaced, pinnedDaemonKey } from "./secure";

const PIN = JSON.stringify({
  endpoint: "ws://192.168.1.4:47800",
  daemonPublic: "key_a",
  label: null,
  relay: null,
});

beforeEach(() => {
  secrets.store.clear();
  forgotten.length = 0;
});

describe("pinnedDaemonKey", () => {
  it("names the pinned daemon", () => {
    secrets.store.set("rein.secure.pin", PIN);
    expect(pinnedDaemonKey()).toBe("key_a");
  });

  it("names nothing while a new pairing waits to replace the pin", () => {
    secrets.store.set("rein.secure.pin", PIN);
    secrets.store.set("rein.secure.pending", "{}");
    expect(pinnedDaemonKey()).toBeNull();
    secrets.store.delete("rein.secure.pending");
    secrets.store.set("rein.secure.pairing-uri", "rein://pair?x");
    expect(pinnedDaemonKey()).toBeNull();
  });

  it("names nothing without a pin", () => {
    expect(pinnedDaemonKey()).toBeNull();
    secrets.store.set("rein.secure.pin", "not json");
    expect(pinnedDaemonKey()).toBeNull();
  });
});

describe("forgetDirectPairing", () => {
  it("forgets the saved threads of the daemon it unpins", async () => {
    secrets.store.set("rein.secure.pin", PIN);
    // Even while a replacement is pending, the old daemon's threads go.
    secrets.store.set("rein.secure.pending", "{}");
    await forgetDirectPairing();
    expect(forgotten).toEqual(["paired:key_a"]);
    expect(secrets.store.has("rein.secure.pin")).toBe(false);
  });

  it("forgets nothing when nothing was pinned", async () => {
    await forgetDirectPairing();
    expect(forgotten).toEqual([]);
  });
});

describe("notePinReplaced", () => {
  it("forgets the old daemon's saved threads when a pairing names another key", () => {
    secrets.store.set("rein.secure.pin", PIN);
    notePinReplaced("key_b");
    expect(forgotten).toEqual(["paired:key_a"]);
  });

  it("forgets nothing when the same daemon is paired again, or none was pinned", () => {
    secrets.store.set("rein.secure.pin", PIN);
    notePinReplaced("key_a");
    secrets.store.clear();
    notePinReplaced("key_b");
    expect(forgotten).toEqual([]);
  });
});
