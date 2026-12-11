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

import { getRemoteState, remoteStore, setLibrarySync } from "./remoteStore";
import { setConnectClient } from "./session";

/** A relay whose answers the test hands out one at a time. */
function heldClient() {
  const calls: { on: boolean; approval: boolean }[] = [];
  const answers: { resolve: () => void; reject: (error: Error) => void }[] = [];
  let open = 0;
  let mostOpen = 0;
  const client = {
    connectUrl: "http://relay.test",
    device: { id: "desktop" },
    setLibrarySync: vi.fn(
      (on: boolean, approval: boolean) =>
        new Promise<void>((resolve, reject) => {
          calls.push({ on, approval });
          open += 1;
          mostOpen = Math.max(mostOpen, open);
          const done = () => {
            open -= 1;
          };
          answers.push({
            resolve: () => {
              done();
              resolve();
            },
            reject: (error) => {
              done();
              reject(error);
            },
          });
        }),
    ),
  };
  return { client, calls, answers, mostOpen: () => mostOpen };
}

/** Lets queued promise callbacks run. */
async function settle() {
  for (let round = 0; round < 10; round += 1) await Promise.resolve();
}

beforeEach(() => {
  host.toasts = [];
  remoteStore.setState({
    ...remoteStore.getState(),
    librarySync: true,
    requireDeviceApproval: true,
  });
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
    expect(relay.calls).toEqual([{ on: false, approval: true }]);
    expect(getRemoteState().librarySync).toBe(true);
    relay.answers[0]?.resolve();
    await settle();
    expect(relay.calls.map((call) => call.on)).toEqual([false, true]);
    relay.answers[1]?.resolve();
    await expect(off).resolves.toBe(true);
    await expect(on).resolves.toBe(true);
    expect(relay.mostOpen()).toBe(1);
    expect(getRemoteState().librarySync).toBe(true);
  });

  it("sends the approval setting along, so an older relay takes the request", async () => {
    remoteStore.setState({ ...remoteStore.getState(), requireDeviceApproval: false });
    const relay = heldClient();
    setConnectClient(relay.client as never);
    const write = setLibrarySync(false);
    await settle();
    relay.answers[0]?.resolve();
    await write;
    expect(relay.calls).toEqual([{ on: false, approval: false }]);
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
});
