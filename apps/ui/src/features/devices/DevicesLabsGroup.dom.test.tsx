// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DeviceProviderConfig, DevicesSettingsView } from "@/gen";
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
      hosts: [],
      providers: [],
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
        case "save_host": {
          const { label, target } = body.request as { label: string; target: string };
          state.settings = { ...state.settings, hosts: [{ id: "mini", label, target }] };
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
        }
        case "save_provider": {
          const { label, setup } = body.request as unknown as DeviceProviderConfig;
          state.settings = {
            ...state.settings,
            providers: [{ provider: { id: "eas.1", label, setup }, has_token: true }],
          };
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
        }
        case "remove_provider":
          state.settings = { ...state.settings, providers: [] };
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
        case "remove_host":
          state.settings = { ...state.settings, hosts: [] };
          return Promise.resolve({ type: "devices_settings", settings: state.settings });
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
  fake.settings = {
    ...fake.settings,
    enabled: true,
    agent_tools: false,
    revision: 1,
    hosts: [],
    providers: [],
  };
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

  it("adds and removes a device host", async () => {
    await act(async () => {
      root.render(<DevicesLabsGroup />);
    });
    await flush();
    const address = container.querySelector(
      'input[aria-label="user@host or SSH alias"]',
    ) as HTMLInputElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(
        address,
        " me@mini ",
      );
      address.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      container
        .querySelector("form")
        ?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    expect(fake.requests.at(-1)?.request).toEqual({
      type: "save_host",
      label: "me@mini",
      target: "me@mini",
    });
    expect(address.value).toBe("");

    const remove = container.querySelector('[aria-label="Remove me@mini"]') as HTMLButtonElement;
    await act(async () => remove.click());
    await flush();
    expect(fake.requests.at(-1)?.request).toEqual({ type: "remove_host", id: "mini" });
    expect(container.querySelector('[aria-label="Remove me@mini"]')).toBeNull();
  });

  it("adds an Expo provider with its limits and never shows its token again", async () => {
    const button = (text: string) =>
      [...container.querySelectorAll("button")].find((one) => one.textContent === text);
    const type = async (label: string, value: string) => {
      const input = container.querySelector(`input[aria-label="${label}"]`) as HTMLInputElement;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(
          input,
          value,
        );
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };
    await act(async () => {
      root.render(<DevicesLabsGroup />);
    });
    await flush();
    await act(async () => button("Add")?.click());
    // A token is needed before anything can be saved.
    await type("Expo project ID", "a415eac6-231a-4b38-b481-3255a59f13b8");
    expect(button("Save")?.disabled).toBe(true);
    await type("Expo access token", " expo-secret ");
    expect(button("Save")?.disabled).toBe(false);
    const form = button("Save")?.closest("form");
    await act(async () => {
      form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    expect(fake.requests.at(-1)?.request).toEqual({
      type: "save_provider",
      label: "Expo Simulators",
      setup: {
        kind: "eas",
        app_id: "a415eac6-231a-4b38-b481-3255a59f13b8",
        max_minutes: 30,
        idle_minutes: 10,
        max_sessions: 1,
        agents_may_start: false,
      },
      token: "expo-secret",
    });

    // Changing it sends no token unless a new one is typed.
    const edit = container.querySelector('[aria-label="Edit Expo Simulators"]') as HTMLElement;
    await act(async () => edit.click());
    expect(
      (container.querySelector('input[aria-label="Expo access token"]') as HTMLInputElement).value,
    ).toBe("");
    await act(async () => {
      button("Save")
        ?.closest("form")
        ?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    const changed = fake.requests.at(-1)?.request;
    expect(changed).toMatchObject({ type: "save_provider", id: "eas.1" });
    expect(changed).not.toHaveProperty("token");

    const remove = container.querySelector('[aria-label="Remove Expo Simulators"]') as HTMLElement;
    await act(async () => remove.click());
    await flush();
    expect(fake.requests.at(-1)?.request).toEqual({ type: "remove_provider", id: "eas.1" });
  });

  it("keeps device hosts from a connection that may not change them", async () => {
    const { hosts: _hosts, providers: _providers, ...rest } = fake.settings;
    fake.settings = { ...rest, editable: false };
    await act(async () => {
      root.render(<DevicesLabsGroup />);
    });
    await flush();
    expect(container.querySelector("form")).toBeNull();
    fake.settings = { ...fake.settings, editable: true };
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
