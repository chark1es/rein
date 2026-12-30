// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

const world = vi.hoisted(() => ({
  computers: [] as { key: string; owner: string | null; proofs: string[]; hosts: string[] }[],
  reachable: [] as string[],
  remote: { phase: "signed_out", machines: [], linkedMachines: [], lastSyncAt: null } as {
    phase: string;
    machines: unknown[];
    linkedMachines: unknown[];
    lastSyncAt: number | null;
  },
  mark: null as string | null,
  /** When the account of now came to this device, where nothing was noted of the last one. */
  arrived: null as number | null,
  /** The account's store has changed. */
  tell: null as (() => void) | null,
}));

vi.mock("@/lib/store/appStore", () => ({
  namedComputers: () => world.computers,
  reachableOwners: () => world.reachable,
  proofsOf: (key: string) => [key],
  onConnectionReady: () => () => undefined,
}));
vi.mock("@/features/remote/remoteStore", () => ({
  getRemoteState: () => world.remote,
  remoteStore: {
    subscribe: (listener: () => void) => {
      world.tell = listener;
      return () => undefined;
    },
  },
}));
vi.mock("@/lib/store/cache/instance", () => ({
  accountMark: () => world.mark,
  signedOutElsewhere: () => false,
  hereSince: () => world.arrived ?? (world.mark === null ? null : Number(world.mark)),
}));

const HOST = "host_studio";
const SLOT = `rein.draft.v2.new-thread.${HOST}.${encodeURIComponent("~/code")}`;
const computer = (id: string) => ({
  key: `machine:${id}`,
  owner: `machine:${id}`,
  proofs: [`machine:${id}`],
  hosts: [HOST],
});
/** A computer as the account lists it, whose daemon names its host after it. */
const listed = (id: string) => ({
  id,
  name: "studio",
  hosts: [{ id: `h_${id}`, name: "studio", kind: "host", distro: null, enabled: true }],
});

/** Loads the module, and says what it would offer. */
async function look(): Promise<string[]> {
  vi.resetModules();
  const { onUnsureHosts, unsureHosts } = await import("./oldHosts");
  onUnsureHosts(() => undefined);
  return unsureHosts().map(({ name }) => name);
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem(SLOT, JSON.stringify({ text: "next task", updatedAt: Date.now() }));
  world.computers = [computer("a")];
  world.reachable = ["machine:a"];
  world.remote = { phase: "signed_out", machines: [], linkedMachines: [], lastSyncAt: null };
  world.mark = null;
  world.arrived = null;
});

describe("words an older build kept under a host's name (ADR-323)", () => {
  it("are offered where they are, and are certainly the only computer's that has it", async () => {
    expect(await look()).toEqual(["studio"]);
    const { hasOldSlot, oldHostOf } = await import("./keptHost");
    expect(oldHostOf(`${HOST}@@machine:a`)).toBe(HOST);
    expect(hasOldSlot(`${HOST}@@machine:a`, "~/code")).toBe(true);
    expect(oldHostOf(`${HOST}@@machine:b`)).toBeNull();
    // Nothing moves by itself.
    expect(Object.keys(localStorage)).toEqual([SLOT]);
  });

  it("are nobody's for certain where two have it, one of them only listed", async () => {
    world.remote = {
      phase: "signed_in",
      machines: [listed("a"), listed("b")],
      linkedMachines: [],
      lastSyncAt: 1,
    };
    expect(await look()).toEqual(["studio"]);
    const { oldHostOf } = await import("./keptHost");
    expect(oldHostOf(`${HOST}@@machine:a`)).toBeNull();
  });

  it("wait for the account's list", async () => {
    world.remote = { ...world.remote, phase: "signed_in" };
    expect(await look()).toEqual([]);
    const { oldHostOf } = await import("./keptHost");
    expect(oldHostOf(`${HOST}@@machine:a`)).toBeNull();

    const { onUnsureHosts, unsureHosts } = await import("./oldHosts");
    await new Promise<void>((resolve) => {
      onUnsureHosts(resolve);
      world.remote = { ...world.remote, lastSyncAt: 1 };
      world.tell?.();
    });
    expect(unsureHosts()).toMatchObject([{ host: HOST, name: "studio" }]);
    expect(oldHostOf(`${HOST}@@machine:a`)).toBe(HOST);
  });

  it("are offered where nobody has the name", async () => {
    world.computers = [];
    expect(await look()).toEqual(["studio"]);
  });

  describe("once somebody signed out here", () => {
    const own = `${HOST}@@machine:a`;
    const isTaken = async () => (await import("./keptHost")).hasOldSlot(own, "~/code");
    const record = (after: string | null) =>
      localStorage.setItem(
        "rein.kept.computers",
        JSON.stringify({
          "machine:old": {
            proofs: ["machine:old"],
            way: "machine:old",
            name: "studio",
            hosts: [HOST],
            at: Date.now(),
            after,
          },
        }),
      );

    it("are not offered to the next person, though the computer is remembered", async () => {
      record(null);
      world.computers = [];
      world.mark = String(Date.now() + 1_000);
      expect(await look()).toEqual([]);
      // They were never thrown away.
      expect(localStorage.getItem(SLOT)).not.toBeNull();
    });

    it("do not come to the next account's computer of the same name", async () => {
      world.mark = String(Date.now() + 1_000);
      expect(await look()).toEqual([]);
      expect(await isTaken()).toBe(false);
    });

    it("are not offered to an account that came after them, though no sign-out was noted", async () => {
      world.remote = {
        phase: "signed_in",
        machines: [listed("a")],
        linkedMachines: [],
        lastSyncAt: 1,
      };
      world.arrived = Date.now() + 1_000;
      expect(await look()).toEqual([]);
      expect(await isTaken()).toBe(false);
      world.arrived = Date.now() - 60_000;
      expect(await look()).toEqual(["studio"]);
    });

    it("are not this device's own where an account's computer has the name, too", async () => {
      world.computers = [
        { ...computer("a"), owner: "paired:k", proofs: ["paired:k"] },
        computer("b"),
      ];
      world.mark = String(Date.now() + 1_000);
      expect(await look()).toEqual([]);
    });

    it("are for whoever is here now if they were written after it", async () => {
      record(null);
      world.mark = String(Date.now() - 1_000);
      expect(await look()).toEqual(["studio"]);
      // The computer of the account before does not make it uncertain either.
      expect(await isTaken()).toBe(true);
    });

    it("are only for the box of a computer that is paired with this device", async () => {
      world.computers = [{ ...computer("a"), owner: "paired:k", proofs: ["paired:k"] }];
      world.mark = String(Date.now() + 1_000);
      // A computer of the account that left can have had the same name.
      expect(await look()).toEqual([]);
      const { hasOldSlot } = await import("./keptHost");
      expect(hasOldSlot(`${HOST}@@paired:k`, "~/code")).toBe(true);
    });

    it("are not this device's own where the account that left had a computer of the name", async () => {
      const own = { ...computer("a"), owner: "paired:k", proofs: ["paired:k"] };
      world.computers = [own];
      world.remote = {
        phase: "signed_in",
        machines: [listed("b")],
        linkedMachines: [],
        lastSyncAt: 1,
      };
      await look();
      // It was never reached from here. Its list goes with the account.
      const { runAccountTeardowns } = await import("@/features/remote/accountTeardown");
      runAccountTeardowns();
      world.remote = { phase: "signed_out", machines: [], linkedMachines: [], lastSyncAt: null };
      world.mark = String(Date.now() + 1_000);
      const { hasOldSlot } = await import("./keptHost");
      expect(hasOldSlot(`${HOST}@@paired:k`, "~/code")).toBe(false);
      const { keptComputers, sweepKeptComputers } = await import("./store/keptComputers");
      expect(Object.keys(keptComputers())).toEqual(["machine:b"]);
      // It is remembered for as long as those words are here.
      const later = Date.now() + 31 * 24 * 60 * 60_000;
      sweepKeptComputers(later);
      expect(Object.keys(keptComputers())).toEqual(["machine:b"]);
      localStorage.removeItem(SLOT);
      sweepKeptComputers(later);
      expect(keptComputers()).toEqual({});
    });

    it("are unsure where this device's own had not answered by then, until it says who it is", async () => {
      const own = { ...computer("a"), owner: "own", proofs: ["own"] };
      world.computers = [{ ...own, key: "local", hosts: [] }];
      world.remote = {
        phase: "signed_in",
        machines: [listed("b")],
        linkedMachines: [],
        lastSyncAt: 1,
      };
      await look();
      const { runAccountTeardowns } = await import("@/features/remote/accountTeardown");
      runAccountTeardowns();
      world.remote = { phase: "signed_out", machines: [], linkedMachines: [], lastSyncAt: null };
      world.mark = String(Date.now() + 1_000);
      const { hasOldSlot } = await import("./keptHost");
      world.computers = [{ ...own, key: "local" }];
      expect(hasOldSlot(`${HOST}@@own`, "~/code")).toBe(false);
      // It is the very computer that was on the list.
      world.computers = [{ ...own, key: "local", proofs: ["own", "machine:b"] }];
      expect(hasOldSlot(`${HOST}@@own`, "~/code")).toBe(true);
    });
  });
});
