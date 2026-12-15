// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DevicesSettingsView } from "@/gen";
import type { DevicesSwitches, ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { DevicesLabsGroup } from "./DevicesLabsGroup";
import { refreshDevices, resetDevicesStore } from "./devicesStore";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
await ensureNamespaces(["settings"]);

const fake = vi.hoisted(() => {
  type Body = { type: string; request: Record<string, unknown> };
  const state = {
    switches: null as DevicesSwitches | null,
    settings: {
      enabled: true,
      agent_tools: false,
      revision: 1,
      control: true,
      editable: true,
    } as DevicesSettingsView,
    requests: [] as Body[],
    listeners: new Set<() => void>(),
  };
  const client = {
    get devices() {
      return state.switches?.enabled ?? true;
    },
    get devicesSwitches() {
      return state.switches;
    },
    onDevicesChanged(listener: () => void) {
      state.listeners.add(listener);
      return () => state.listeners.delete(listener);
    },
    onDevicesSwitchesChanged(listener: () => void) {
      state.listeners.add(listener);
      return () => state.listeners.delete(listener);
    },
    noteDevicesSwitches(next: DevicesSwitches) {
      state.switches = next;
      for (const listener of [...state.listeners]) listener();
      return true;
    },
    noteDevicesEnabled: () => undefined,
    onSessionEnd: () => () => undefined,
    request(body: Body) {
      state.requests.push(body);
      switch (body.request.type) {
        // A stalled adb: the listing never answers in time.
        case "list":
          return Promise.reject(
            new ReinRequestError({
              code: "timeout",
              message: "The request timed out",
              hint: "",
            } as never),
          );
        case "settings":
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
        case "set_settings": {
          state.settings = {
            ...state.settings,
            ...(body.request as Partial<DevicesSettingsView>),
            revision: state.settings.revision + 1,
          };
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
        }
        default:
          return Promise.resolve({ type: "ack" });
      }
    },
  };
  return Object.assign(state, { client });
});

vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return { ...actual, getClient: () => fake.client, onClientChange: () => () => undefined };
});

const client = fake.client as unknown as ReinClient;
let root: Root;
let container: HTMLElement;

async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  fake.switches = null;
  fake.requests = [];
  fake.settings = { ...fake.settings, enabled: true, agent_tools: false, revision: 1 };
  resetDevicesStore(client);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const agents = () =>
  container.querySelector('[aria-label="Agents can use devices"]') as HTMLElement;

describe("DevicesLabsGroup", () => {
  it("reads and saves the switches without waiting on a device listing", async () => {
    // A listing ran and timed out, as with a stalled adb.
    await refreshDevices(client);
    await act(async () => {
      root.render(<DevicesLabsGroup />);
    });
    await flush();
    expect(fake.requests.map((r) => r.request.type)).toEqual(["list", "settings"]);
    expect(agents().hasAttribute("data-disabled")).toBe(false);
    expect(container.textContent).not.toContain("timed out");

    await act(async () => {
      agents().click();
    });
    await flush();
    expect(fake.requests.at(-1)?.request).toEqual({ type: "set_settings", agent_tools: true });
    // What was saved is what shows.
    expect(fake.switches).toMatchObject({ agent_tools: true, revision: 2 });
    expect(agents().hasAttribute("data-checked")).toBe(true);
  });

  it("reads whether it may change the switches when a push already brought them", async () => {
    // Another client changed a switch before Labs first opened: the push
    // carries the switches but not whether this connection may edit them.
    act(() => {
      client.noteDevicesSwitches({ enabled: true, agent_tools: true, revision: 3 });
    });
    await act(async () => {
      root.render(<DevicesLabsGroup />);
    });
    await flush();
    expect(fake.requests.map((r) => r.request.type)).toEqual(["settings"]);
    // An admin can change them.
    expect(agents().hasAttribute("data-disabled")).toBe(false);
    expect(container.textContent).not.toContain("Only a device with admin access");
  });
});
