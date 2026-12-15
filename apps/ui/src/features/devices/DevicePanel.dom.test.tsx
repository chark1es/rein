// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { DeviceStreamEnd, DeviceSummary, DevicesView, ThreadSummary } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { DevicePanel, nothingInstalled, pickDevice } from "./DevicePanel";
import { refreshDevices, resetDevicesStore } from "./devicesStore";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// The tab loads lazily with its namespaces (docs/performance.md).
await ensureNamespaces(PANE_NAMESPACES.devicePanel);

const RUNNING: DevicesView = {
  enabled: true,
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
};

const fake = vi.hoisted(() => {
  type Body = { type: string; request: Record<string, unknown> };
  const state = {
    devices: true as boolean | null,
    view: null as DevicesView | null,
    /** How long a listing takes, in ms. */
    listDelay: 0,
    /** While set, listings wait for it. */
    listHold: null as Promise<void> | null,
    sessionEnd: new Set<() => void>(),
    ready: new Set<() => void>(),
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
    onSessionEnd(listener: () => void) {
      state.sessionEnd.add(listener);
      return () => state.sessionEnd.delete(listener);
    },
    onReady(listener: () => void) {
      state.ready.add(listener);
      return () => state.ready.delete(listener);
    },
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
        case "list": {
          const view = state.view;
          if (state.listHold) return state.listHold.then(() => ({ type: "devices", view }));
          if (state.listDelay === 0) return Promise.resolve({ type: "devices", view });
          return new Promise((resolve) =>
            setTimeout(() => resolve({ type: "devices", view }), state.listDelay),
          );
        }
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
  fake.listDelay = 0;
  fake.listHold = null;
  fake.sessionEnd.clear();
  fake.ready.clear();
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
  it("keeps the picked device, shows the first running one before a pick, and never swaps a lost pick", () => {
    const tablet = { id: "avd:Tablet", avd: "Tablet", name: "Tablet" };
    expect(pickDevice(RUNNING.devices, tablet).device?.id).toBe("avd:Tablet");
    expect(pickDevice(RUNNING.devices, null).device?.id).toBe("emulator-5554");
    expect(pickDevice(RUNNING.devices, { id: "gone", avd: null, name: "Gone" })).toEqual({
      device: null,
      lost: true,
    });
    expect(pickDevice([], null)).toEqual({ device: null, lost: false });
  });

  it("follows an AVD to the emulator it starts as", () => {
    const phone: DeviceSummary = {
      ...(RUNNING.devices[0] as DeviceSummary),
      id: "R58M123ABC",
      name: "Galaxy S23",
      kind: "physical",
    };
    const booted = [
      phone,
      { ...(RUNNING.devices[0] as DeviceSummary), id: "emulator-5556", avd: "Tablet" },
    ];
    const tablet = { id: "avd:Tablet", avd: "Tablet", name: "Tablet" };
    expect(pickDevice(booted, tablet).device?.id).toBe("emulator-5556");
  });

  it("never takes an emulator serial another AVD now uses for the picked one", () => {
    const pixel = { id: "emulator-5554", avd: "Pixel_8", name: "Pixel 8" };
    const reused: DeviceSummary[] = [
      { ...(RUNNING.devices[0] as DeviceSummary), name: "Tablet", avd: "Tablet" },
      {
        ...(RUNNING.devices[1] as DeviceSummary),
        id: "avd:Pixel_8",
        name: "Pixel 8",
        avd: "Pixel_8",
      },
    ];
    expect(pickDevice(reused, pixel).device?.id).toBe("avd:Pixel_8");
    // Not listed at all: lost, not the serial's new owner.
    expect(pickDevice(reused.slice(0, 1), pixel)).toEqual({ device: null, lost: true });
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

  it("shows a device paired without terminal access no screen and no controls that drive", async () => {
    fake.view = { ...RUNNING, control: false };
    await render();
    // No dead keys beside a note that says it can't drive.
    for (const key of ["Back", "Home", "Recents", "Rotate", "Start", "Stop"]) {
      expect(container.querySelector(`button[aria-label="${key}"]`)).toBeNull();
    }
    expect(fake.requests.some((r) => r.request.type === "input")).toBe(false);
    // Watching a screen needs terminal access too: nothing is asked for.
    expect(fake.requests.some((r) => r.request.type === "watch")).toBe(false);
    expect(container.querySelector(".q-dev-screen")).toBeNull();
    expect(container.textContent).toContain("Watching and driving devices needs terminal access");
    // The Android emulator is not described in the Mac Simulator's words.
    expect(container.textContent).not.toContain("Simulator app");
  });

  it("says an iOS Simulator is view-only in its own words, and an Android one in Android's", async () => {
    const simulator: DeviceSummary = {
      id: "A1B2C3D4-0000-4000-8000-000000000001",
      name: "iPhone 16",
      platform: "ios",
      kind: "simulator",
      state: "running",
      os_version: "iOS 18.2",
      accepts_input: false,
    };
    fake.view = { ...RUNNING, devices: [simulator] };
    await render();
    still(1);
    expect(container.textContent).toContain("Use the Simulator app on that Mac");

    act(() => root.unmount());
    root = createRoot(container);
    resetDevicesStore(client);
    const viewOnlyAndroid = { ...(RUNNING.devices[0] as DeviceSummary), accepts_input: false };
    fake.view = { ...RUNNING, devices: [viewOnlyAndroid] };
    await render();
    still(1);
    expect(container.textContent).toContain("This device doesn't take input from rein");
    expect(container.textContent).not.toContain("Simulator app");
  });

  it("offers Rotate for an emulator and not for a phone", async () => {
    const phone: DeviceSummary = {
      id: "R58M123ABC",
      name: "Galaxy S23",
      platform: "android",
      kind: "physical",
      state: "running",
      os_version: "14",
      accepts_input: true,
    };
    fake.view = { ...RUNNING, devices: [phone] };
    await render();
    expect(container.querySelector('button[aria-label="Home"]')).not.toBeNull();
    expect(container.querySelector('button[aria-label="Rotate"]')).toBeNull();
  });

  it("shows a listing that takes longer than the poll", async () => {
    vi.useFakeTimers();
    try {
      fake.listDelay = 5000;
      await act(async () => {
        root.render(<DevicePanel thread={thread} />);
      });
      for (let elapsed = 0; elapsed < 5000; elapsed += 500) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(500);
        });
      }
      expect(container.textContent).toContain("Pixel 8 API 35");
      // One listing at a time: the poll waited for the slow one.
      expect(fake.requests.filter((r) => r.request.type === "list")).toHaveLength(1);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4000);
      });
      expect(fake.requests.filter((r) => r.request.type === "list")).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps an AVD picked through its start beside a running phone, and asks when a device goes", async () => {
    const phone: DeviceSummary = {
      id: "R58M123ABC",
      name: "Galaxy S23",
      platform: "android",
      kind: "physical",
      state: "running",
      os_version: "14",
      accepts_input: true,
    };
    const pixelOff: DeviceSummary = {
      id: "avd:Pixel_8",
      name: "Pixel 8",
      platform: "android",
      kind: "emulator",
      state: "off",
      os_version: null,
      accepts_input: false,
      avd: "Pixel_8",
    };
    fake.view = { ...RUNNING, devices: [phone, pixelOff] };
    await render();
    // The phone is running, so it is shown first; the person picks the AVD.
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Galaxy S23");
    const trigger = container.querySelector(".q-dev-pick") as HTMLButtonElement;
    await act(async () => {
      trigger.click();
    });
    await flush();
    const option = [...document.querySelectorAll('[role="menuitemradio"]')].find((item) =>
      item.textContent?.includes("Pixel 8"),
    ) as HTMLElement;
    await act(async () => {
      option.click();
    });
    await flush();
    expect(container.textContent).toContain("Pixel 8 is off.");
    const picked = fake.requests.length;

    // It starts: the AVD becomes an emulator serial, still beside the phone.
    fake.view = {
      ...RUNNING,
      devices: [phone, { ...pixelOff, id: "emulator-5556", state: "running", accepts_input: true }],
    };
    await act(async () => {
      await refreshDevices(client);
    });
    await flush();
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Pixel 8");
    const watches = fake.requests.slice(picked).filter((r) => r.request.type === "watch");
    expect(watches.map((r) => r.request.device_id)).toEqual(["emulator-5556"]);

    // It goes away: the view asks rather than showing the person's phone.
    fake.view = { ...RUNNING, devices: [phone] };
    const before = fake.requests.filter((r) => r.request.type === "watch").length;
    await act(async () => {
      await refreshDevices(client);
    });
    await flush();
    expect(container.textContent).toContain("Pixel 8 is no longer on this computer");
    expect(fake.requests.filter((r) => r.request.type === "watch")).toHaveLength(before);
  });

  it("stops watching while the page is hidden and watches again when it shows", async () => {
    await render();
    still(1);
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(fake.requests.at(-1)?.request).toEqual({ type: "unwatch", stream_id: 7 });
      visibility.mockReturnValue("visible");
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      await flush();
      expect(fake.requests.at(-1)?.request).toEqual({ type: "watch", device_id: "emulator-5554" });
    } finally {
      visibility.mockRestore();
    }
  });

  it("drops taps and typing while the link is down, and takes them again once the new watch draws", async () => {
    await render();
    still(1);
    const screen = () => container.querySelector(".q-dev-screen") as HTMLElement;
    const image = () => container.querySelector(".q-dev-screen img") as HTMLImageElement;
    const tap = () => {
      image().getBoundingClientRect = () =>
        ({ left: 0, top: 0, width: 100, height: 200 }) as DOMRect;
      act(() => {
        screen().dispatchEvent(
          new PointerEvent("pointerdown", { bubbles: true, clientX: 50, clientY: 50, button: 0 }),
        );
        screen().dispatchEvent(
          new PointerEvent("pointerup", { bubbles: true, clientX: 50, clientY: 50, button: 0 }),
        );
      });
    };
    const inputs = () => fake.requests.filter((r) => r.request.type === "input");

    vi.useFakeTimers();
    try {
      // Typing waits a moment for more; the link drops before it goes.
      act(() => {
        screen().dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "a" }));
      });
      // A press starts on the old screen and ends after the drop.
      image().getBoundingClientRect = () =>
        ({ left: 0, top: 0, width: 100, height: 200 }) as DOMRect;
      act(() => {
        screen().dispatchEvent(
          new PointerEvent("pointerdown", { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
        );
      });
      act(() => {
        for (const listener of fake.sessionEnd) listener();
      });
      act(() => {
        screen().dispatchEvent(
          new PointerEvent("pointerup", { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
        );
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(500);
      });
    } finally {
      vi.useRealTimers();
    }
    // The old still stays, dimmed, and nothing reaches the device.
    expect(screen().classList.contains("stale")).toBe(true);
    expect(container.textContent).toContain("Connecting to the screen");
    tap();
    expect(inputs()).toEqual([]);

    // The next connection watches again: still nothing until its first still.
    act(() => {
      for (const listener of fake.ready) listener();
    });
    await flush();
    expect(fake.requests.filter((r) => r.request.type === "watch")).toHaveLength(2);
    tap();
    expect(inputs()).toEqual([]);
    still(1);
    expect(screen().classList.contains("stale")).toBe(false);
    tap();
    expect(inputs().map((r) => r.request.input)).toEqual([{ type: "tap", x: 0.5, y: 0.25 }]);
  });

  it("keeps showing its first choice when a later listing puts another device first", async () => {
    const phone: DeviceSummary = {
      id: "R58M123ABC",
      name: "Galaxy S23",
      platform: "android",
      kind: "physical",
      state: "running",
      os_version: "14",
      accepts_input: true,
    };
    const pixel = { ...(RUNNING.devices[0] as DeviceSummary), avd: "Pixel_8" };
    fake.view = { ...RUNNING, devices: [phone, pixel] };
    await render();
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Galaxy S23");
    fake.view = { ...RUNNING, devices: [pixel, phone] };
    await act(async () => {
      await refreshDevices(client);
    });
    await flush();
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Galaxy S23");
    expect(
      fake.requests.filter((r) => r.request.type === "watch").map((r) => r.request.device_id),
    ).toEqual(["R58M123ABC"]);
  });

  it("does not follow an emulator serial to the AVD that took it over", async () => {
    const pixel: DeviceSummary = { ...(RUNNING.devices[0] as DeviceSummary), avd: "Pixel_8" };
    const pixelOff: DeviceSummary = {
      ...(RUNNING.devices[1] as DeviceSummary),
      id: "avd:Pixel_8",
      name: "Pixel 8 API 35",
      avd: "Pixel_8",
    };
    const tablet: DeviceSummary = { ...pixel, name: "Tablet", avd: "Tablet" };
    fake.view = { ...RUNNING, devices: [pixel] };
    await render();
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Pixel 8 API 35");
    fake.view = { ...RUNNING, devices: [tablet, pixelOff] };
    await act(async () => {
      await refreshDevices(client);
    });
    await flush();
    expect(container.querySelector(".q-dev-pick-t")?.textContent).toBe("Pixel 8 API 35");
    expect(container.textContent).toContain("Pixel 8 API 35 is off.");
  });

  it("lists again before it watches an emulator once the page shows again", async () => {
    const pixel: DeviceSummary = { ...(RUNNING.devices[0] as DeviceSummary), avd: "Pixel_8" };
    fake.view = { ...RUNNING, devices: [pixel] };
    await render();
    still(1);
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      // Meanwhile Pixel stopped and Tablet started on the same serial.
      fake.view = {
        ...RUNNING,
        devices: [
          { ...pixel, name: "Tablet", avd: "Tablet" },
          {
            ...(RUNNING.devices[1] as DeviceSummary),
            id: "avd:Pixel_8",
            name: "Pixel 8 API 35",
            avd: "Pixel_8",
          },
        ],
      };
      let release: () => void = () => undefined;
      fake.listHold = new Promise<void>((resolve) => {
        release = resolve;
      });
      const watchesBefore = fake.requests.filter((r) => r.request.type === "watch").length;
      visibility.mockReturnValue("visible");
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      await flush();
      // Not watched on the old list: the serial may be someone else's now.
      expect(fake.requests.filter((r) => r.request.type === "watch")).toHaveLength(watchesBefore);
      fake.listHold = null;
      release();
      await flush();
      await flush();
      expect(container.textContent).toContain("Pixel 8 API 35 is off.");
      expect(fake.requests.filter((r) => r.request.type === "watch")).toHaveLength(watchesBefore);
    } finally {
      visibility.mockRestore();
    }
  });
});
