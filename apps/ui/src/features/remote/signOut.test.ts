import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  restarts: 0,
  forgotten: [] as string[],
  signedOutElsewhere: false,
}));

// Saved threads (ADR-094): what each path asks to forget.
vi.mock("@/lib/store/cache/instance", () => ({
  forgetSavedThreads: async () => {
    host.forgotten.push("all");
  },
  forgetSavedTarget: async (target: string) => {
    host.forgotten.push(target);
  },
  askedAccount: () => null,
  setAccountArrival: () => undefined,
  forgetRemovedMachines: () => undefined,
  signedOutElsewhere: () => host.signedOutElsewhere,
  isLeftOver: () => host.signedOutElsewhere,
  accountMark: () => null,
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  navigate: vi.fn(),
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "offline" } }),
  restartConnection: () => {
    host.restarts += 1;
  },
}));

import { failedRecordingScope, keepFailedRecording } from "@/features/voice/dictationStore";
import { readBootConfig } from "@/lib/client/config";
import { machineSessionKeys, remoteSessionKey } from "@/lib/client/secure";
import { peekSecret, rememberSecret } from "@/lib/platform/secrets";
import { readSearchHistory, rememberSearch } from "@/lib/searchHistory";
import { type ActiveRemote, readActiveRemote, writeActiveRemote } from "./active";
import { deleteAccount, getRemoteState, onAccountTeardown, signOut } from "./remoteStore";
import { savedMachineIds, saveMachines } from "./savedMachines";
import { setConnectClient } from "./session";
import { keepTicketFor, ticketMachineIds } from "./sessionTickets";

const ACTIVE: ActiveRemote = {
  connectUrl: "https://connect.example",
  machineId: "mac_1",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["100.101.5.4:47800", "relay:https://connect.example"],
  online: true,
  relay: true,
};

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key) => map.get(key) ?? null,
    key: (index) => [...map.keys()][index] ?? null,
    removeItem: (key) => {
      map.delete(key);
    },
    setItem: (key, value) => {
      map.set(key, value);
    },
  };
}

beforeEach(() => {
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    location: { search: "" },
  });
  writeActiveRemote(ACTIVE);
  host.restarts = 0;
  host.forgotten = [];
});

afterEach(() => {
  setConnectClient(null);
  vi.unstubAllGlobals();
});

describe("signOut", () => {
  it("returns to local before a hung relay revocation can answer", async () => {
    let phaseWhenRevoked: string | null = null;
    // A relay request that never settles and ignores aborts: the worst case
    // for the old code, which awaited it before local cleanup.
    vi.stubGlobal("fetch", () => {
      phaseWhenRevoked = getRemoteState().phase;
      return new Promise<Response>(() => {});
    });
    setConnectClient({
      revokeSession: () => fetch("https://connect.example/v1/auth/logout"),
    } as never);

    await signOut();

    expect(phaseWhenRevoked).toBe("signed_out");
    expect(readActiveRemote()).toBeNull();
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().phase).toBe("signed_out");
    expect(host.restarts).toBe(1);
    expect(readBootConfig().remote).toBe(false);
  });
});

describe("signing out", () => {
  it("forgets every machine's resume tickets, the side sessions' included", async () => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response(null, { status: 204 })));
    setConnectClient({ revokeSession: async () => undefined } as never);
    const keys = machineSessionKeys("mac_1");
    expect(keys).toEqual([
      "rein.secure.session.mac_1",
      "rein.secure.session.mac_1.probe",
      "rein.secure.session.mac_1.update",
      "rein.secure.session.mac_1.providers",
    ]);
    for (const key of keys) rememberSecret(key, "{}");

    await signOut();

    for (const key of keys) expect(peekSecret(key)).toBeNull();
  });
});

describe("signing out before the account was read", () => {
  it("forgets the tickets of the computers dialed from the last launch", async () => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response(null, { status: 204 })));
    setConnectClient({ revokeSession: async () => undefined } as never);
    expect(getRemoteState().machines).toEqual([]);
    saveMachines({ userId: "u_1", deviceId: "d_1", connectUrl: ACTIVE.connectUrl }, [
      { descriptor: { ...ACTIVE, machineId: "mac_2" }, accountTrusted: true },
    ]);
    const keys = machineSessionKeys("mac_2");
    for (const key of keys) rememberSecret(key, "{}");

    await signOut();

    for (const key of keys) expect(peekSecret(key)).toBeNull();
    expect(savedMachineIds()).toEqual([]);
  });
});

describe("a ticket of a computer no list names, such as one switched off", () => {
  it("goes when signing out, and none is kept once another tab signed out", async () => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response(null, { status: 204 })));
    setConnectClient({ revokeSession: async () => undefined } as never);
    expect(keepTicketFor("mac_off")).toBe(true);
    const keys = machineSessionKeys("mac_off");
    // An SSH computer's ticket is not the account's.
    const ssh = remoteSessionKey("ssh:0123456789abcdef");
    for (const key of [...keys, ssh]) rememberSecret(key, "{}");

    await signOut();

    for (const key of keys) expect(peekSecret(key)).toBeNull();
    expect(peekSecret(ssh)).toBe("{}");
    expect(ticketMachineIds()).toEqual([]);

    host.signedOutElsewhere = true;
    try {
      expect(keepTicketFor("mac_off")).toBe(false);
      expect(ticketMachineIds()).toEqual([]);
    } finally {
      host.signedOutElsewhere = false;
    }
  });
});

describe("leaving the account", () => {
  it("ends every side session's work before the app reconnects, page or no page", async () => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response(null, { status: 204 })));
    setConnectClient({ revokeSession: async () => undefined } as never);
    const order: string[] = [];
    const stop = onAccountTeardown(() => order.push(`teardown before ${host.restarts} restarts`));
    // One feature's cleanup failing does not keep the person signed in.
    const broken = onAccountTeardown(() => {
      throw new Error("boom");
    });
    try {
      await signOut();
    } finally {
      stop();
      broken();
    }
    expect(order).toEqual(["teardown before 0 restarts"]);
    expect(getRemoteState().phase).toBe("signed_out");
  });

  it("drops a dictation recording kept for Try again", async () => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response(null, { status: 204 })));
    setConnectClient({ revokeSession: async () => undefined } as never);
    keepFailedRecording(new Blob(["audio"]), "host/thread-a");
    expect(failedRecordingScope()).toBe("host/thread-a");
    await signOut();
    expect(failedRecordingScope()).toBeNull();
  });
});

describe("deleteAccount", () => {
  it("signs out here only after Connect deleted the account", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", () => {
      calls.push("fetch");
      return Promise.resolve(new Response(null, { status: 204 }));
    });
    setConnectClient({
      device: { id: "device-1" },
      deleteAccount: async () => {
        calls.push("delete");
        // Nothing local changed yet: a failure must leave the person here.
        expect(readActiveRemote()).not.toBeNull();
      },
      revokeSession: async () => {
        calls.push("revoke");
      },
      deregisterPushDevice: async () => {
        calls.push("deregister");
      },
    } as never);

    await expect(deleteAccount()).resolves.toEqual({ ok: true });

    // The session is already gone on Connect: nothing is revoked or
    // deregistered after the delete.
    expect(calls).toEqual(["delete"]);
    expect(readActiveRemote()).toBeNull();
    expect(getRemoteState().phase).toBe("signed_out");
    expect(host.restarts).toBe(1);
    // Nothing saved from the deleted account stays on this device.
    expect(host.forgotten).toEqual(["all"]);
  });

  it("keeps the session and returns the reason when Connect refuses", async () => {
    setConnectClient({
      device: { id: "device-1" },
      deleteAccount: async () => {
        throw { status: 429, code: "rate_limited", message: "Slow down.", hint: null };
      },
      revokeSession: async () => undefined,
    } as never);

    await expect(deleteAccount()).resolves.toEqual({
      ok: false,
      error: { kind: "sent", text: "Slow down." },
    });
    expect(readActiveRemote()).toEqual(ACTIVE);
    expect(host.restarts).toBe(0);
  });
});

describe("file bytes kept with drafts", () => {
  it("are forgotten on sign-out, while the drafts keep their references", async () => {
    const key = "rein.attachments.v1.thread%3Ahost_a%1Fth_1";
    const blob = { id: "ab".repeat(32), name: "shot.png", mime: "image/png", size: 3 };
    const reference = { key: "att-1", name: "shot.png", mime: "image/png", size: 3, blob };
    window.localStorage.setItem(
      key,
      JSON.stringify({ updatedAt: 1_000, items: [{ ...reference, data: "AQID" }] }),
    );
    setConnectClient({ revokeSession: async () => undefined } as never);
    await signOut();
    expect(JSON.parse(window.localStorage.getItem(key) ?? "null")).toEqual({
      updatedAt: 1_000,
      items: [reference],
    });
  });
});

describe("recent searches", () => {
  it("are forgotten on sign-out: the next account must not be offered them", async () => {
    rememberSearch("the merger");
    expect(readSearchHistory()).toEqual(["the merger"]);
    setConnectClient({ revokeSession: async () => undefined } as never);
    await signOut();
    expect(readSearchHistory()).toEqual([]);
    expect(window.localStorage.getItem("rein.threadSearchHistory")).toBeNull();
  });
});

describe("saved threads", () => {
  it("are all forgotten on sign-out", async () => {
    setConnectClient({ revokeSession: async () => undefined } as never);
    await signOut();
    expect(host.forgotten).toEqual(["all"]);
  });

  it("of the computer in use are forgotten when it is left", async () => {
    const { forgetMachine } = await import("./remoteStore");
    forgetMachine();
    expect(host.forgotten).toEqual(["machine:mac_1"]);
    expect(readActiveRemote()).toBeNull();
  });
});
