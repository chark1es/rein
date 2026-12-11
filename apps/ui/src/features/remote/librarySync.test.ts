import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  toasts: [] as { variant?: string; title?: string; description?: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: (toast: { title?: string; description?: string }) => host.toasts.push(toast),
  restartConnection: () => undefined,
  navigate: vi.fn(),
  getState: () => ({ connection: { status: "online" } }),
}));

import type { ConnectMeResponse, LibrarySyncResponse } from "@/gen";
import { getRemoteState, refresh, remoteStore, setLibrarySync } from "./remoteStore";
import { setConnectClient } from "./session";

type Answer = {
  resolve: (stored?: LibrarySyncResponse) => void;
  reject: (error: Error) => void;
};

/** The switch revision rein-connect is at, shared by every test relay. */
let relayRevision = 0;

/** A switch write as rein-connect stores it: at the next revision. */
function stored(on: boolean): LibrarySyncResponse {
  relayRevision += 1;
  return { library_sync: on, revision: relayRevision };
}

/** A relay whose answers the test hands out one at a time. */
function heldClient() {
  const calls: boolean[] = [];
  const answers: Answer[] = [];
  const reads: ((me: ConnectMeResponse) => void)[] = [];
  const machineReads: ((machines: []) => void)[] = [];
  let open = 0;
  let mostOpen = 0;
  const client = {
    connectUrl: "http://relay.test",
    device: { id: "desktop" },
    setLibrarySync: vi.fn(
      (on: boolean) =>
        new Promise<LibrarySyncResponse | undefined>((resolve, reject) => {
          calls.push(on);
          open += 1;
          mostOpen = Math.max(mostOpen, open);
          answers.push({
            // As rein-connect answers: what it stored, at a new revision.
            resolve: (answer = stored(on)) => {
              open -= 1;
              resolve(answer);
            },
            reject: (error) => {
              open -= 1;
              reject(error);
            },
          });
        }),
    ),
    // Read alongside `/v1/me`, and awaited only for a device that does not
    // wait for approval; the machine list is held until the test answers.
    machines: vi.fn(
      () =>
        new Promise<[]>((resolve) => {
          machineReads.push(resolve);
        }),
    ),
    linkedMachines: vi.fn(async () => null),
    listPairings: vi.fn(async () => []),
    // `/v1/me`, held until the test answers. The device still waits for
    // approval, so the refresh reads nothing else.
    me: vi.fn(
      () =>
        new Promise<ConnectMeResponse>((resolve) => {
          reads.push(resolve);
        }),
    ),
  };
  return { client, calls, answers, reads, machineReads, mostOpen: () => mostOpen };
}

/**
 * What `/v1/me` says, the switch as given (absent: an older relay), at
 * rein-connect's current revision unless one is given. By default this
 * device still waits for approval, so a refresh reads nothing else.
 */
function me(
  librarySync: boolean | undefined,
  options: { revision?: number; waiting?: boolean } = {},
): ConnectMeResponse {
  return {
    user: { id: "u", email: "a@example.com", display_name: null, avatar_url: null },
    devices: [],
    waiting:
      options.waiting === false
        ? []
        : [
            {
              device_id: "desktop",
              code: "123456",
              expires_at: new Date(Date.now() + 60_000).toISOString(),
            },
          ],
    ...(librarySync === undefined
      ? {}
      : {
          library_sync: librarySync,
          library_sync_revision: options.revision ?? relayRevision,
        }),
  } as ConnectMeResponse;
}

/** Lets queued promise callbacks run. */
async function settle() {
  for (let round = 0; round < 10; round += 1) await Promise.resolve();
}

beforeEach(async () => {
  host.toasts = [];
  // What a relay with the switch says at sign-in: on.
  const relay = heldClient();
  setConnectClient(relay.client as never);
  const read = refresh();
  await settle();
  relay.reads[0]?.(me(true));
  await read;
  remoteStore.setState({ ...remoteStore.getState(), requireDeviceApproval: true });
});

afterEach(() => {
  setConnectClient(null);
});

describe("the account's sync switch (ADR-135)", () => {
  it("writes quick flips one at a time, in the order they were made", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const off = setLibrarySync(false);
    const on = setLibrarySync(true);
    await settle();
    // The second write waits for the first, so it cannot land first.
    expect(relay.calls).toEqual([false]);
    expect(getRemoteState().librarySync).toBe(true);
    relay.answers[0]?.resolve();
    await settle();
    expect(relay.calls).toEqual([false, true]);
    relay.answers[1]?.resolve();
    await expect(off).resolves.toBe(true);
    await expect(on).resolves.toBe(true);
    expect(relay.mostOpen()).toBe(1);
    expect(getRemoteState().librarySync).toBe(true);
  });

  it("sends the switch alone, never the approval setting", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const write = setLibrarySync(false);
    await settle();
    relay.answers[0]?.resolve();
    await write;
    expect(relay.client.setLibrarySync.mock.calls).toEqual([[false]]);
  });

  it("is not offered by a relay without the switch, and writes nothing there", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const read = refresh();
    await settle();
    relay.reads[0]?.(me(undefined));
    await read;
    expect(getRemoteState().librarySyncSupported).toBe(false);
    expect(getRemoteState().librarySync).toBe(true);
    await expect(setLibrarySync(false)).resolves.toBe(false);
    expect(relay.calls).toEqual([]);
    expect(getRemoteState().librarySync).toBe(true);
  });

  it("a write answered without what was stored is not confirmed", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    relay.client.setLibrarySync.mockImplementationOnce(async () => undefined);
    await expect(setLibrarySync(false)).resolves.toBe(false);
    expect(getRemoteState().librarySync).toBe(true);
    expect(host.toasts).toHaveLength(1);
  });

  it("a failed last write shows what rein-connect last accepted", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const off = setLibrarySync(false);
    const on = setLibrarySync(true);
    await settle();
    relay.answers[0]?.resolve();
    await settle();
    relay.answers[1]?.reject(new Error("offline"));
    await expect(off).resolves.toBe(true);
    await expect(on).resolves.toBe(false);
    expect(getRemoteState().librarySync).toBe(false);
    expect(host.toasts).toHaveLength(1);
  });

  it("a failed write while a later one is queued leaves the switch to the later one", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const off = setLibrarySync(false);
    const on = setLibrarySync(true);
    await settle();
    relay.answers[0]?.reject(new Error("offline"));
    await expect(off).resolves.toBe(false);
    expect(getRemoteState().librarySync).toBe(true);
    await settle();
    relay.answers[1]?.resolve();
    await expect(on).resolves.toBe(true);
    expect(getRemoteState().librarySync).toBe(true);
  });

  it("a refresh that began before a write cannot put back the older value", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    // The refresh reads on; the person turns sync off while it is out.
    const read = refresh();
    await settle();
    const off = setLibrarySync(false);
    await settle();
    relay.answers[0]?.resolve();
    await expect(off).resolves.toBe(true);
    relay.reads[0]?.(me(true));
    await read;
    expect(getRemoteState().librarySync).toBe(false);
  });

  it("a refresh with no write waiting shows another device's change, and a failure falls back to it", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const read = refresh();
    await settle();
    relay.reads[0]?.(me(false));
    await read;
    expect(getRemoteState().librarySync).toBe(false);
    const on = setLibrarySync(true);
    await settle();
    relay.answers[0]?.reject(new Error("offline"));
    await expect(on).resolves.toBe(false);
    expect(getRemoteState().librarySync).toBe(false);
  });

  // GPT round 3 P0: a write still queued when the person signs in to
  // another account is dropped, never sent to that account.
  it("drops writes queued in a session that ended", async () => {
    const first = heldClient();
    setConnectClient(first.client as never);
    const off = setLibrarySync(false);
    const on = setLibrarySync(true);
    await settle();
    expect(first.calls).toEqual([false]);

    // Another account signs in while the first write is out.
    const second = heldClient();
    setConnectClient(second.client as never);
    first.answers[0]?.resolve();
    await expect(off).resolves.toBe(false);
    await expect(on).resolves.toBe(false);
    expect(first.calls).toEqual([false]);
    expect(second.calls).toEqual([]);
    expect(host.toasts).toHaveLength(0);

    // The new session reads its own account's switch.
    const read = refresh();
    await settle();
    second.reads[0]?.(me(true));
    await read;
    expect(getRemoteState().librarySync).toBe(true);
  });

  // GPT round 3 P1: the refresh read `/v1/me` (on), then waited for the
  // machine list; the person turned sync off meanwhile. The refresh puts
  // its answer on screen after the write, so it must not show on.
  it("a refresh that waited for the machine list cannot put back the older value", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const read = refresh();
    await settle();
    relay.reads[0]?.(me(true, { waiting: false }));
    await settle();
    const off = setLibrarySync(false);
    await settle();
    relay.answers[0]?.resolve();
    await expect(off).resolves.toBe(true);
    expect(getRemoteState().librarySync).toBe(false);
    relay.machineReads[0]?.([]);
    await expect(read).resolves.toBe(true);
    expect(getRemoteState().librarySync).toBe(false);
  });

  // GPT round 3 P1: two refreshes out at once can answer out of order. The
  // answer with the older switch revision is not shown.
  it("an answer with an older switch revision is not shown", async () => {
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const older = refresh();
    const newer = refresh();
    await settle();
    relay.reads[1]?.(me(false, { revision: 7 }));
    await newer;
    expect(getRemoteState().librarySync).toBe(false);
    relay.reads[0]?.(me(true, { revision: 6 }));
    await older;
    expect(getRemoteState().librarySync).toBe(false);
  });
});
