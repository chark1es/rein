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
}));

vi.mock("@/lib/store/appStore", () => ({
  namedComputers: () => world.computers,
  reachableOwners: () => world.reachable,
  proofsOf: (key: string) => [key],
  onConnectionReady: () => () => undefined,
}));
vi.mock("@/features/remote/remoteStore", () => ({
  getRemoteState: () => world.remote,
  remoteStore: { subscribe: () => () => undefined },
}));
vi.mock("@/lib/store/cache/instance", () => ({ accountMark: () => world.mark }));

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

/** Loads the module, lets it look once, and says what it would offer. */
async function look(): Promise<string[]> {
  vi.resetModules();
  const { onUnsureHosts, unsureHosts } = await import("./oldHosts");
  await new Promise<void>((resolve) => {
    onUnsureHosts(resolve);
  });
  return unsureHosts().map(({ name }) => name);
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem(SLOT, JSON.stringify({ text: "next task", updatedAt: Date.now() }));
  world.computers = [computer("a")];
  world.reachable = ["machine:a"];
  world.remote = { phase: "signed_out", machines: [], linkedMachines: [], lastSyncAt: null };
  world.mark = null;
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
  });

  it("are offered where nobody has the name, unless somebody signed out here since", async () => {
    world.computers = [];
    expect(await look()).toEqual(["studio"]);
    world.mark = "a sign-out";
    expect(await look()).toEqual([]);
    // They were never thrown away.
    expect(localStorage.getItem(SLOT)).not.toBeNull();
  });
});
