// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const mock = vi.hoisted(() => ({
  state: { focus: null as string | null, localHostId: null as string | null },
}));
vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
}));

import type { ReinClient } from "@/lib/client/client";
import { type KeptHosts, resetKeptHostsForTests, setKeptHosts } from "@/lib/keptHost";
import { useVisit } from "./visit";

let owners: Map<object, string>;
beforeEach(() => {
  mock.state = { focus: null, localHostId: null };
  owners = new Map();
  setKeptHosts({ ofClient: (client: object) => owners.get(client) ?? null } as KeptHosts);
});
afterEach(() => {
  cleanup();
  resetKeptHostsForTests();
});

const client = () => ({}) as ReinClient;
function visiting(first: ReinClient, perClient: boolean) {
  const view = renderHook(({ by }) => useVisit(by, perClient), { initialProps: { by: first } });
  return {
    key: () => view.result.current.key,
    owner: () => view.result.current.owner,
    now: (by: ReinClient) => act(() => view.rerender({ by })),
  };
}

it("goes on while the computer only becomes known, and ends with another one of its name", () => {
  const one = client();
  const page = visiting(one, false);
  const before = page.key();
  mock.state = { focus: null, localHostId: "studio" };
  owners.set(one, "journal:a");
  page.now(one);
  expect(page.key()).toBe(before);
  // The same address and the same host name, and another computer behind them.
  owners.set(one, "journal:b");
  page.now(one);
  expect(page.key()).not.toBe(before);
  expect(page.owner()).toEqual({ machine: null, host: "studio", computer: "journal:b" });
});

it("ends with another host id, as before", () => {
  const one = client();
  mock.state = { focus: null, localHostId: "studio" };
  const page = visiting(one, false);
  const before = page.key();
  mock.state = { focus: null, localHostId: "laptop" };
  page.now(one);
  expect(page.key()).not.toBe(before);
});

it("outlives a client that was replaced for the same computer only where the page asks for it", () => {
  const [one, next] = [client(), client()];
  mock.state = { focus: null, localHostId: "studio" };
  owners.set(one, "paired:1");
  owners.set(next, "machine:1");
  const kept = visiting(one, false);
  const ended = visiting(one, true);
  const before = [kept.key(), ended.key()];
  kept.now(next);
  ended.now(next);
  expect(kept.key()).toBe(before[0]);
  expect(ended.key()).not.toBe(before[1]);
  // From now on it is told by the name the new client has for it.
  owners.set(next, "machine:2");
  kept.now(next);
  expect(kept.key()).not.toBe(before[0]);
});
