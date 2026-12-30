// @vitest-environment jsdom

import { cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({
  front: "local",
  client: { workspaceUpdatesSupported: true },
  ready: new Set<(key: string) => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
  frontMachine: () => app.front,
  getClient: () => app.client,
  clientFor: () => app.client,
  onClientChange: () => () => undefined,
  onMachineReady: (listener: (key: string) => void) => {
    app.ready.add(listener);
    return () => app.ready.delete(listener);
  },
}));

import { useWorkspaceUpdates } from "./useWorkspaceUpdates";

beforeEach(() => {
  app.front = "local";
});
afterEach(cleanup);

const reconnected = (key: string) => {
  for (const listener of app.ready) listener(key);
};

it.each(["local", "machine:m_1"])("notices that %s is back while it is in front", (front) => {
  app.front = front;
  const missed = vi.fn();
  renderHook(() => useWorkspaceUpdates(null, "/work", true, () => undefined, missed));
  reconnected("machine:m_2");
  expect(missed).not.toHaveBeenCalled();
  reconnected(front);
  expect(missed).toHaveBeenCalledTimes(1);
});

it("follows a computer that was named, whichever is in front", () => {
  const missed = vi.fn();
  renderHook(() => useWorkspaceUpdates("machine:m_1", "/work", true, () => undefined, missed));
  reconnected("local");
  expect(missed).not.toHaveBeenCalled();
  reconnected("machine:m_1");
  expect(missed).toHaveBeenCalledTimes(1);
});
