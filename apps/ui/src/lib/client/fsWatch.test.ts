import { beforeEach, describe, expect, it, vi } from "vitest";

const { appState } = vi.hoisted(() => ({
  appState: {
    current: null as unknown,
    changeListeners: new Set<(client: unknown) => void>(),
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => appState.current,
  onClientChange: (listener: (client: unknown) => void) => {
    appState.changeListeners.add(listener);
    return () => appState.changeListeners.delete(listener);
  },
}));

import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { retainWorkspaceWatch, watchedWorkspaces } from "./fsWatch";

type ReadyListener = (info: { reconnected: boolean }) => void;

function makeClient() {
  const requests: unknown[] = [];
  const readyListeners = new Set<ReadyListener>();
  return {
    requests,
    request: async (request: unknown) => {
      requests.push(request);
      return { type: "ack" };
    },
    onReady: (listener: ReadyListener) => {
      readyListeners.add(listener);
      return () => readyListeners.delete(listener);
    },
    ready: (reconnected: boolean) => {
      for (const listener of readyListeners) listener({ reconnected });
    },
    listenerCount: () => readyListeners.size,
  };
}

type FakeClient = ReturnType<typeof makeClient>;

function ready(client: FakeClient, reconnected: boolean): void {
  client.ready(reconnected);
}

/** Replaces the store's client the way a sign-in or re-pair would. */
function replaceClient(): FakeClient {
  const client = makeClient();
  appState.current = client;
  for (const listener of appState.changeListeners) listener(client);
  return client;
}

describe("workspace watch refcount", () => {
  let client: FakeClient;

  beforeEach(() => {
    appState.current = makeClient();
    client = appState.current as FakeClient;
    client.requests.length = 0;
  });

  it("watches once for two views and unwatches after the last release", () => {
    const ide = retainWorkspaceWatch("host_1", "/work");
    const preview = retainWorkspaceWatch("host_1", "/work");
    expect(client.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/work", paths: [], batch: true },
    ]);

    ide();
    expect(client.requests).toHaveLength(1);

    preview();
    expect(client.requests.at(-1)).toEqual({ type: "fs_unwatch", workspace: "/work" });
  });

  it("is safe to release twice and to watch different workspaces", () => {
    const first = retainWorkspaceWatch("host_1", "/a");
    const second = retainWorkspaceWatch("host_1", "/b");
    first();
    first();
    expect(
      client.requests.filter((entry) => (entry as { type: string }).type === "fs_unwatch"),
    ).toEqual([{ type: "fs_unwatch", workspace: "/a" }]);
    second();
    expect(watchedWorkspaces()).toEqual([]);
  });

  it("starts a fresh watch after everyone left", () => {
    retainWorkspaceWatch("host_1", "/work")();
    retainWorkspaceWatch("host_1", "/work")();
    expect(client.requests.map((entry) => (entry as { type: string }).type)).toEqual([
      "fs_watch",
      "fs_unwatch",
      "fs_watch",
      "fs_unwatch",
    ]);
  });

  it("re-sends held watches after a reconnect, and only then", () => {
    const release = retainWorkspaceWatch("host_1", "/work");
    client.requests.length = 0;

    ready(client, false);
    expect(client.requests).toEqual([]);

    ready(client, true);
    expect(client.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/work", paths: [], batch: true },
    ]);

    release();
    client.requests.length = 0;
    ready(client, true);
    expect(client.requests).toEqual([]);
  });

  it("re-sends held watches on a replacement client", () => {
    const first = retainWorkspaceWatch("host_1", "/work");
    const replacement = replaceClient();
    expect(replacement.requests).toEqual([]);

    // A replacement client has never been sent the watch, so its first ready
    // notice counts even though the transport reports no reconnect.
    ready(replacement, false);
    expect(replacement.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/work", paths: [], batch: true },
    ]);

    // A late notice on the replaced client must not send anything.
    client.requests.length = 0;
    ready(client, true);
    expect(client.requests).toEqual([]);

    // The held watch is released on the connection that carries it.
    first();
    expect(replacement.requests.at(-1)).toEqual({ type: "fs_unwatch", workspace: "/work" });
  });

  it("re-sends a watch retained before a replacement client is ready", () => {
    const first = retainWorkspaceWatch("host_1", "/work");
    const replacement = replaceClient();
    // A second workspace is retained before the replacement client's first
    // ready notice. Sending it must not count the earlier watch as sent too.
    const second = retainWorkspaceWatch("host_1", "/other");
    expect(replacement.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/other", paths: [], batch: true },
    ]);

    ready(replacement, false);
    expect(replacement.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/other", paths: [], batch: true },
      { type: "fs_watch", host: "host_1", workspace: "/work", paths: [], batch: true },
    ]);

    // Both are now outstanding on this client; a later ready sends nothing.
    ready(replacement, false);
    expect(replacement.requests).toHaveLength(2);

    first();
    second();
    expect(watchedWorkspaces()).toEqual([]);
  });

  it("sends one watch per workspace after a client replacement", () => {
    const ide = retainWorkspaceWatch("host_1", "/work");
    const preview = retainWorkspaceWatch("host_1", "/work");
    const replacement = replaceClient();

    ready(replacement, false);
    expect(replacement.requests).toEqual([
      { type: "fs_watch", host: "host_1", workspace: "/work", paths: [], batch: true },
    ]);

    ide();
    preview();
    expect(watchedWorkspaces()).toEqual([]);
  });

  it("are sent again when taken before the computer at an address said who it is", () => {
    let computer: string | null = null;
    setKeptHosts({ ofComputer: () => computer, front: () => "local" } as unknown as KeptHosts);
    const early = retainWorkspaceWatch("host_1", "/early");
    computer = "journal:early_watch";
    ready(client, false);
    client.requests.length = 0;
    ready(client, true);
    expect(client.requests).toMatchObject([{ type: "fs_watch", workspace: "/early" }]);
    // Not to the next one that answers there.
    computer = "journal:early_watch_other";
    client.requests.length = 0;
    ready(client, true);
    expect(client.requests).toEqual([]);
    early();
    setKeptHosts(null);
  });

  it("are not asked of another computer, which has its own for the same folder", () => {
    let computer = "paired:a";
    setKeptHosts({ ofComputer: () => computer, front: () => "local" } as unknown as KeptHosts);
    const here = retainWorkspaceWatch("host_1", "/work");
    computer = "paired:b";
    const other = replaceClient();
    ready(other, false);
    expect(other.requests).toEqual([]);

    const there = retainWorkspaceWatch("host_1", "/work");
    const watched = {
      type: "fs_watch",
      host: "host_1",
      workspace: "/work",
      paths: [],
      batch: true,
    };
    expect(other.requests).toEqual([watched]);
    // The first one's view goes: that ends the first one's watch, not this one.
    here();
    expect(other.requests).toEqual([watched]);
    expect(client.requests.at(-1)).toEqual({ type: "fs_unwatch", workspace: "/work" });
    there();
    expect(other.requests.at(-1)).toEqual({ type: "fs_unwatch", workspace: "/work" });
    setKeptHosts(null);
  });

  it("subscribes to the ready notice once per client", () => {
    const first = retainWorkspaceWatch("host_1", "/a");
    const second = retainWorkspaceWatch("host_1", "/b");
    expect(client.listenerCount()).toBe(1);
    first();
    second();

    const replacement = replaceClient();
    retainWorkspaceWatch("host_1", "/c")();
    expect(replacement.listenerCount()).toBe(1);
    expect(client.listenerCount()).toBe(0);
  });
});

describe("changes missed while no connection carried the watch", () => {
  let client: FakeClient;

  beforeEach(() => {
    client = replaceClient();
  });

  /** Lets the answers that are due arrive. */
  async function settle(): Promise<void> {
    for (let index = 0; index < 6; index += 1) await Promise.resolve();
  }

  /** Holds the answer to each `fs_watch`; every entry lets one through, or refuses it. */
  function holdWatches(target: FakeClient) {
    const held: Array<(accepted: boolean) => void> = [];
    const send = target.request;
    target.request = async (request: unknown) => {
      const answer = await send(request);
      if ((request as { type: string }).type !== "fs_watch") return answer;
      if (!(await new Promise<boolean>((resolve) => held.push(resolve)))) {
        throw new Error("refused");
      }
      return answer;
    };
    return held;
  }

  it("tells every view once the re-sent watch is acknowledged, not before", async () => {
    const held = holdWatches(client);
    const ide = vi.fn();
    const preview = vi.fn();
    const releases = [
      retainWorkspaceWatch("host_1", "/work", ide),
      retainWorkspaceWatch("host_1", "/work", preview),
    ];
    await settle();
    held.shift()?.(true);
    await settle();
    // The first watch: its views read their files as they opened.
    expect(ide).not.toHaveBeenCalled();

    ready(client, true);
    await settle();
    expect(ide).not.toHaveBeenCalled();
    held.shift()?.(true);
    await settle();
    expect(ide).toHaveBeenCalledTimes(1);
    expect(preview).toHaveBeenCalledTimes(1);
    for (const release of releases) release();
  });

  it("tells the views on a replacement client too", async () => {
    const missed = vi.fn();
    const release = retainWorkspaceWatch("host_1", "/work", missed);
    await settle();
    const replacement = replaceClient();
    await settle();
    expect(missed).not.toHaveBeenCalled();
    ready(replacement, false);
    await settle();
    expect(missed).toHaveBeenCalledTimes(1);
    release();
  });

  it("says nothing for a connection that already went away again", async () => {
    const missed = vi.fn();
    const release = retainWorkspaceWatch("host_1", "/work", missed);
    await settle();
    const held = holdWatches(client);
    ready(client, true);
    await settle();
    ready(client, true);
    await settle();
    expect(held).toHaveLength(2);
    held[0]?.(true);
    await settle();
    expect(missed).not.toHaveBeenCalled();
    held[1]?.(true);
    await settle();
    expect(missed).toHaveBeenCalledTimes(1);
    release();
  });

  it("asks again at the next ready notice after a watch was refused", async () => {
    const missed = vi.fn();
    const release = retainWorkspaceWatch("host_1", "/work", missed);
    await settle();
    const held = holdWatches(client);
    ready(client, true);
    await settle();
    held.shift()?.(false);
    await settle();
    expect(missed).not.toHaveBeenCalled();

    // A computer brought back to the front reports no reconnect.
    ready(client, false);
    await settle();
    held.shift()?.(true);
    await settle();
    expect(missed).toHaveBeenCalledTimes(1);
    release();
  });

  it("keeps two computers' same path apart, and leaves a released view alone", async () => {
    const here = vi.fn();
    const there = vi.fn();
    const gone = vi.fn();
    const releases = [
      retainWorkspaceWatch("host_1", "/work", here),
      retainWorkspaceWatch("host_2", "/work", there),
    ];
    retainWorkspaceWatch("host_1", "/work", gone)();
    await settle();
    // This computer is `host_1`: it refuses the other one's watch.
    const held = holdWatches(client);
    ready(client, true);
    await settle();
    held[0]?.(true);
    held[1]?.(false);
    await settle();
    expect(here).toHaveBeenCalledTimes(1);
    expect(there).not.toHaveBeenCalled();
    expect(gone).not.toHaveBeenCalled();

    // `fs_unwatch` names no computer, so the last one to leave sends it.
    client.requests.length = 0;
    releases[1]?.();
    expect(client.requests).toEqual([]);
    releases[0]?.();
    expect(client.requests).toEqual([{ type: "fs_unwatch", workspace: "/work" }]);
  });
});
