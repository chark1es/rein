// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { DeviceStreamEnd, DevicesView, ThreadSummary } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { DevicePanel, nothingInstalled, pickDevice } from "./DevicePanel";
import { resetDevicesStore } from "./devicesStore";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// The tab loads lazily with its namespaces (docs/performance.md).
await ensureNamespaces(PANE_NAMESPACES.devicePanel);

const RUNNING: DevicesView = {
  enabled: true,
  agent_tools: false,
  tools: [
    { tool: "adb", state: "found" },
    { tool: "emulator", state: "found" },
    { tool: "simctl", state: "unsupported" },
  ],
  devices: [
    {
      id: "emulator-5554",
      name: "Pixel 8 API 35",
      platform: "android",
      kind: "emulator",
      state: "running",
      os_version: "15",
      accepts_input: true,
    },
    {
      id: "avd:Tablet",
      name: "Tablet",
      platform: "android",
      kind: "emulator",
      state: "off",
      os_version: null,
      accepts_input: false,
    },
  ],
  problems: [],
  control: true,
  editable: true,
};

const fake = vi.hoisted(() => {
  type Body = { type: string; request: Record<string, unknown> };
  const state = {
    devices: true as boolean | null,
    view: null as DevicesView | null,
    requests: [] as Body[],
    sent: [] as Uint8Array[],
    binary: new Set<(data: ArrayBuffer) => void>(),
    ended: new Set<(ended: { streamId: number; reason: DeviceStreamEnd }) => void>(),
  };
  const client = {
    get devices() {
      return state.devices;
    },
    onDevicesChanged: () => () => undefined,
    noteDevicesEnabled: () => undefined,
    onSessionEnd: () => () => undefined,
    onBinary(listener: (data: ArrayBuffer) => void) {
      state.binary.add(listener);
      return () => state.binary.delete(listener);
    },
    onDeviceStreamEnded(listener: (ended: { streamId: number; reason: DeviceStreamEnd }) => void) {
      state.ended.add(listener);
      return () => state.ended.delete(listener);
    },
    sendBinary(data: Uint8Array) {
      state.sent.push(data);
    },
    request(body: Body) {
      state.requests.push(body);
      switch (body.request.type) {
        case "list":
          return Promise.resolve({ type: "devices", view: state.view });
        case "watch":
          return Promise.resolve({ type: "device_watch", stream_id: 7 });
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

const thread = { thread_id: "t1", host: "atlas" } as ThreadSummary;
const client = fake.client as unknown as ReinClient;

let root: Root;
let container: HTMLElement;

async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function render() {
  await act(async () => {
    root.render(<DevicePanel thread={thread} />);
  });
  await flush();
}

beforeEach(() => {
  fake.devices = true;
  fake.view = RUNNING;
  fake.requests = [];
  fake.sent = [];
  resetDevicesStore(client);
  URL.createObjectURL = vi.fn(() => `blob:still-${Math.random()}`);
  URL.revokeObjectURL = vi.fn();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function still(seq: number) {
  const bytes = encodeBinaryFrame({
    kind: BinaryKind.DeviceFrame,
    streamId: 7,
    seq,
    payload: new Uint8Array([0xff, 0xd8, 0xff]),
  });
  act(() => {
    for (const listener of fake.binary) listener(bytes.buffer as ArrayBuffer);
  });
}

describe("pickDevice", () => {
  it("keeps the picked device, else shows the first running one", () => {
    expect(pickDevice(RUNNING.devices, "avd:Tablet")?.id).toBe("avd:Tablet");
    expect(pickDevice(RUNNING.devices, "gone")?.id).toBe("emulator-5554");
    expect(pickDevice([], null)).toBeNull();
  });

  it("calls a computer with neither adb nor simctl empty-handed", () => {
    expect(nothingInstalled(RUNNING)).toBe(false);
    expect(
      nothingInstalled({
        ...RUNNING,
        tools: [
          { tool: "adb", state: "missing" },
          { tool: "simctl", state: "unsupported" },
        ],
      }),
    ).toBe(true);
  });
});

describe("DevicePanel", () => {
  it("shows the setup state with each missing tool and how to install it", async () => {
    fake.view = {
      ...RUNNING,
      devices: [],
      tools: [
        { tool: "adb", state: "missing" },
        { tool: "emulator", state: "missing" },
        { tool: "simctl", state: "unsupported" },
      ],
    };
    await render();
    expect(container.textContent).toContain("Set up devices");
    expect(container.textContent).toContain("Android SDK Platform-Tools (adb)");
    expect(container.textContent).toContain("ANDROID_HOME");
    expect(container.textContent).toContain("iOS Simulators need a Mac.");
  });

  it("says to update a computer without the device hub", async () => {
    fake.devices = null;
    await render();
    expect(container.textContent).toContain("Update this computer");
    expect(fake.requests).toEqual([]);
  });

  it("watches the running device, draws its stills, says it drew them and unwatches on close", async () => {
    await render();
    expect(fake.requests.map((r) => r.request.type)).toEqual(["list", "watch"]);
    still(1);
    const image = container.querySelector(".q-dev-screen img") as HTMLImageElement;
    expect(image).not.toBeNull();
    act(() => {
      image.dispatchEvent(new Event("load"));
    });
    // The credit: an empty device frame carrying the seq it drew.
    const ack = decodeBinaryFrame(fake.sent.at(-1) as Uint8Array);
    expect(ack).toMatchObject({ kind: BinaryKind.DeviceFrame, streamId: 7, seq: 1 });
    expect(ack?.payload.length).toBe(0);

    act(() => root.unmount());
    root = createRoot(container);
    expect(fake.requests.at(-1)?.request).toEqual({ type: "unwatch", stream_id: 7 });
  });

  it("turns a click into a tap at the fraction of the screen", async () => {
    await render();
    still(1);
    const image = container.querySelector(".q-dev-screen img") as HTMLImageElement;
    image.getBoundingClientRect = () =>
      ({ left: 100, top: 50, width: 200, height: 400 }) as DOMRect;
    const screen = container.querySelector(".q-dev-screen") as HTMLElement;
    act(() => {
      screen.dispatchEvent(
        new PointerEvent("pointerdown", { bubbles: true, clientX: 150, clientY: 150, button: 0 }),
      );
      screen.dispatchEvent(
        new PointerEvent("pointerup", { bubbles: true, clientX: 150, clientY: 150, button: 0 }),
      );
    });
    expect(fake.requests.at(-1)?.request).toEqual({
      type: "input",
      device_id: "emulator-5554",
      input: { type: "tap", x: 0.25, y: 0.25 },
    });
  });

  it("sends Home from the tool bar", async () => {
    await render();
    const home = container.querySelector('button[aria-label="Home"]') as HTMLButtonElement;
    act(() => home.click());
    expect(fake.requests.at(-1)?.request).toEqual({
      type: "input",
      device_id: "emulator-5554",
      input: { type: "key", key: "home" },
    });
  });

  it("says why the screen stopped and watches again on request", async () => {
    await render();
    still(1);
    act(() => {
      for (const listener of fake.ended) listener({ streamId: 7, reason: { kind: "device_gone" } });
    });
    expect(container.textContent).toContain("The device stopped or was unplugged.");
    const again = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Watch again"),
    ) as HTMLButtonElement;
    act(() => again.click());
    await flush();
    expect(fake.requests.filter((r) => r.request.type === "watch")).toHaveLength(2);
  });

  it("offers Start for a device that is off", async () => {
    fake.view = { ...RUNNING, devices: [RUNNING.devices[1] as DevicesView["devices"][number]] };
    await render();
    expect(container.textContent).toContain("Tablet is off.");
    const start = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Start",
    ) as HTMLButtonElement;
    act(() => start.click());
    await flush();
    expect(fake.requests.some((r) => r.request.type === "start")).toBe(true);
  });

  it("leaves a phone that can only watch without controls that drive", async () => {
    fake.view = { ...RUNNING, control: false };
    await render();
    const home = container.querySelector('button[aria-label="Home"]') as HTMLButtonElement;
    expect(home.getAttribute("aria-disabled")).toBe("true");
    act(() => home.click());
    expect(fake.requests.some((r) => r.request.type === "input")).toBe(false);
    expect(container.textContent).toContain("This device can watch but not drive");
  });
});
