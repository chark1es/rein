/**
 * Demo mode's device hub (ADR-153): an Android emulator that runs, an AVD and
 * an iOS Simulator that start when asked, and screens drawn here on a canvas
 * so the Device tab shows a live, tappable screen without a real device.
 *
 * `?scenario=devices` turns Labs → Devices on; `?scenario=devices-setup`
 * turns it on with none of the tools installed, the tab's setup state.
 * Added to `devices`: `devices-phone` plugs in an Android phone,
 * `devices-unplug` plugs one in and unplugs it a few seconds after the first
 * listing, `devices-viewonly` is a device paired without terminal access, and
 * `devices-cloud` has an Expo provider whose device starts after the question
 * about its cost.
 */

import type {
  DeviceHostConfig,
  DeviceInput,
  DeviceProviderConfig,
  DeviceSummary,
  DevicesRequest,
  DevicesSettingsView,
  DevicesView,
  ProtoError,
  ResponseBody,
  ServerFrame,
} from "@/gen";
import { BinaryKind, encodeBinaryFrame } from "./binary";

type Callbacks = {
  ok: (response: ResponseBody) => void;
  err: (code: ProtoError["code"], message: string, hint: string | null) => void;
  transient: (frame: ServerFrame) => void;
  binary: (bytes: ArrayBuffer) => void;
  later: (ms: number, run: () => void) => void;
};

type Screen = {
  app: string | null;
  typed: string;
  landscape: boolean;
  ripple: [number, number] | null;
};

const APPS = [
  { name: "Phone", color: "#3d7bd9" },
  { name: "Messages", color: "#2f9e6e" },
  { name: "Chrome", color: "#d9a33d" },
  { name: "Camera", color: "#5b6170" },
  { name: "Photos", color: "#d9573d" },
  { name: "Maps", color: "#3daad9" },
  { name: "Clock", color: "#7a5bd9" },
  { name: "Settings", color: "#6b7280" },
  { name: "Weather", color: "#3d8fd9" },
  { name: "Calendar", color: "#2f7fd9" },
  { name: "Files", color: "#4f9e3d" },
  { name: "Store", color: "#c2410c" },
] as const;

/** Whether this page can draw: a real browser, not jsdom. */
function canDraw(): boolean {
  return (
    typeof document !== "undefined" &&
    typeof navigator !== "undefined" &&
    !navigator.userAgent.includes("jsdom")
  );
}

export class MockDevices {
  enabled: boolean;
  private agentTools = false;
  private revision = 0;
  private readonly noTools: boolean;
  private devices: DeviceSummary[];
  private readonly screens = new Map<string, Screen>();
  private readonly watches = new Map<number, string>();
  private nextStream = 1;
  private seq = 0;
  private disposed = false;

  /** The console port the next started AVD gets, as the emulator numbers them. */
  private nextPort = 5556;
  /** This device may watch and drive (paired with terminal access). */
  private readonly control: boolean;
  /** When the plugged-in phone is unplugged, once the first listing set it. */
  private unplugAt: number | null = null;
  private readonly unplug: boolean;
  private hosts: DeviceHostConfig[] = [];
  private providers: DeviceProviderConfig[] = [];

  constructor(scenario: string) {
    const tokens = scenario.split(",");
    this.noTools = tokens.includes("devices-setup");
    this.enabled =
      this.noTools || tokens.some((token) => token === "devices" || token.startsWith("devices-"));
    this.control = !tokens.includes("devices-viewonly");
    this.unplug = tokens.includes("devices-unplug");
    const phone = this.unplug || tokens.includes("devices-phone");
    this.devices = this.noTools
      ? []
      : [
          {
            id: "emulator-5554",
            name: "Pixel 8 API 35",
            platform: "android",
            kind: "emulator",
            state: "running",
            os_version: "15",
            accepts_input: true,
            avd: "Pixel_8_API_35",
          },
          {
            id: "avd:Pixel_Tablet_API_34",
            name: "Pixel Tablet API 34",
            platform: "android",
            kind: "emulator",
            state: "off",
            os_version: null,
            accepts_input: false,
            avd: "Pixel_Tablet_API_34",
          },
          ...(phone
            ? [
                {
                  id: "R58M123ABCD",
                  name: "Galaxy S23",
                  platform: "android",
                  kind: "physical",
                  state: "running",
                  os_version: "14",
                  accepts_input: true,
                } satisfies DeviceSummary,
              ]
            : []),
          {
            id: "6F1A2C3D-4B5E-4F60-8A7B-9C0D1E2F3A4B",
            name: "iPhone 16 Pro",
            platform: "ios",
            kind: "simulator",
            state: "off",
            os_version: "iOS 18.2",
            accepts_input: false,
          },
        ];
    if (tokens.includes("devices-cloud")) {
      this.saveProvider({
        id: "eas.demo",
        label: "Expo",
        setup: {
          kind: "eas",
          app_id: "a415eac6-231a-4b38-b481-3255a59f13b8",
          max_minutes: 30,
          idle_minutes: 10,
          max_sessions: 1,
          agents_may_start: false,
        },
      });
    }
  }

  /** Saves a provider and lists one device of its own for it. */
  private saveProvider(provider: DeviceProviderConfig): void {
    this.providers = [...this.providers.filter((known) => known.id !== provider.id), provider];
    this.devices = this.devices.filter((device) => device.host !== provider.id);
    const { setup } = provider;
    const billed = setup.kind === "eas";
    this.devices.push({
      id: `${provider.id}/ios-1`,
      name: billed ? "Expo iPhone" : "iPhone 17",
      platform: "ios",
      kind: "simulator",
      state: "off",
      os_version: null,
      accepts_input: false,
      host: provider.id,
      lease: {
        billed,
        max_minutes: setup.max_minutes,
        ...(setup.kind === "eas" ? { idle_minutes: setup.idle_minutes } : {}),
      },
    });
  }

  dispose(): void {
    this.disposed = true;
  }

  private view(): DevicesView {
    const tool = (found: boolean) => (found ? "found" : "missing");
    return {
      enabled: this.enabled,
      tools: this.enabled
        ? [
            { tool: "adb", state: tool(!this.noTools) },
            { tool: "emulator", state: tool(!this.noTools) },
            { tool: "simctl", state: tool(!this.noTools) },
            { tool: "serve_sim", state: tool(!this.noTools) },
            { tool: "agent_device", state: tool(!this.noTools) },
          ]
        : [],
      devices: this.enabled ? this.devices.map((device) => ({ ...device })) : [],
      problems: [],
      control: this.control,
      hosts: [
        ...this.hosts.map((host) => ({ ...host, state: "connecting" as const })),
        ...this.providers.map((provider) => ({ ...provider, state: "ready" as const })),
      ].map(({ id, label, state }) => ({ id, label, state, message: null, tools: [] })),
      open: [],
    };
  }

  private settings(): DevicesSettingsView {
    return {
      enabled: this.enabled,
      agent_tools: this.agentTools,
      revision: this.revision,
      control: this.control,
      editable: true,
      hosts: [...this.hosts],
      providers: this.providers.map((provider) => ({ provider, has_token: true })),
    };
  }

  private screen(id: string): Screen {
    let screen = this.screens.get(id);
    if (!screen) {
      screen = { app: null, typed: "", landscape: false, ripple: null };
      this.screens.set(id, screen);
    }
    return screen;
  }

  handle(request: DevicesRequest, call: Callbacks): void {
    if (request.type === "settings") {
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "set_settings") {
      if (request.enabled !== undefined) this.enabled = request.enabled;
      if (request.agent_tools !== undefined) this.agentTools = request.agent_tools;
      this.revision += 1;
      if (!this.enabled) this.endAll(call);
      call.transient({
        kind: "devices_enabled",
        enabled: this.enabled,
        agent_tools: this.agentTools,
        revision: this.revision,
      });
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "save_host") {
      const id = request.id ?? `host-${this.hosts.length + 1}`;
      const host = { id, label: request.label, target: request.target };
      this.hosts = [...this.hosts.filter((known) => known.id !== id), host];
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "remove_host") {
      this.hosts = this.hosts.filter((host) => host.id !== request.id);
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "save_provider") {
      const id = request.id ?? `${request.setup.kind}.${this.providers.length + 1}`;
      this.saveProvider({ id, label: request.label, setup: request.setup });
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "remove_provider") {
      const { id } = request;
      this.providers = this.providers.filter((provider) => provider.id !== id);
      for (const device of this.devices) if (device.host === id) this.endFor(device.id, call);
      this.devices = this.devices.filter((device) => device.host !== id);
      call.ok({ type: "devices_settings", settings: this.settings() });
      return;
    }
    if (request.type === "list") {
      if (this.unplug) {
        this.unplugAt ??= Date.now() + 5000;
        if (Date.now() >= this.unplugAt) {
          const index = this.devices.findIndex((device) => device.kind === "physical");
          const [phone] = index >= 0 ? this.devices.splice(index, 1) : [];
          if (phone) this.endFor(phone.id, call);
        }
      }
      call.ok({ type: "devices", view: this.view() });
      return;
    }
    if (request.type === "unwatch") {
      this.watches.delete(request.stream_id);
      call.ok({ type: "ack" });
      return;
    }
    if (!this.enabled) {
      call.err(
        "forbidden",
        "Devices is turned off on this computer",
        "Turn it on in Settings → Labs → Devices",
      );
      return;
    }
    if (!this.control) {
      call.err(
        "forbidden",
        "This device needs the terminal scope for that",
        "Pair it again with terminal access",
      );
      return;
    }
    const device = this.devices.find((entry) => entry.id === request.device_id);
    if (!device) {
      call.err(
        "not_found",
        `No device "${request.device_id}" on this computer`,
        "List the devices again",
      );
      return;
    }
    if (request.type === "start" && device.lease?.billed) {
      call.err(
        "conflict",
        "This device is billed to your Expo account",
        "Update this app, then start it and agree to the cost",
      );
      return;
    }
    switch (request.type) {
      case "start":
      case "start_billed":
        device.state = "booting";
        call.ok({ type: "ack" });
        call.later(2400, () => {
          // Stopped while it was starting.
          if (device.state !== "booting") return;
          // Like adb: a started AVD is listed by its emulator serial.
          if (device.id.startsWith("avd:")) {
            device.id = `emulator-${this.nextPort}`;
            this.nextPort += 2;
          }
          device.state = "running";
          device.accepts_input = true;
          if (device.platform === "android") device.os_version = "14";
        });
        return;
      case "stop":
        device.state = "off";
        device.accepts_input = false;
        this.endFor(device.id, call);
        if (device.avd) device.id = `avd:${device.avd}`;
        call.ok({ type: "ack" });
        return;
      case "watch": {
        if (device.state !== "running") {
          call.err("conflict", "The device is not running", "Start it, then try again");
          return;
        }
        const streamId = this.nextStream++;
        this.watches.set(streamId, device.id);
        call.ok({ type: "device_watch", stream_id: streamId });
        call.later(120, () => this.draw(device, call));
        return;
      }
      case "input":
        if (!device.accepts_input) {
          call.err(
            "unsupported",
            "Input to an iOS Simulator needs serve-sim on its Mac",
            "Run npm install -g serve-sim there, then try again",
          );
          return;
        }
        this.apply(device.id, request.input);
        call.ok({ type: "ack" });
        call.later(60, () => this.draw(device, call));
        call.later(360, () => {
          this.screen(device.id).ripple = null;
          this.draw(device, call);
        });
        return;
    }
  }

  private apply(id: string, input: DeviceInput): void {
    const screen = this.screen(id);
    switch (input.type) {
      case "tap": {
        screen.ripple = [input.x, input.y];
        if (screen.app === null) {
          const app = this.appAt(screen, input.x, input.y);
          if (app) screen.app = app;
        }
        return;
      }
      case "swipe":
        screen.ripple = [input.to_x, input.to_y];
        return;
      case "text":
        screen.typed = (screen.typed + input.text).slice(-40);
        return;
      case "key":
        if (input.key === "home") screen.app = null;
        if (input.key === "back") screen.app = null;
        if (input.key === "delete") screen.typed = screen.typed.slice(0, -1);
        return;
      case "rotate":
        screen.landscape = !screen.landscape;
        return;
    }
  }

  /** The app icon under a tap on the home screen, by the layout `draw` uses. */
  private appAt(screen: Screen, x: number, y: number): string | null {
    const cols = screen.landscape ? 6 : 4;
    const top = screen.landscape ? 0.3 : 0.42;
    const rowHeight = screen.landscape ? 0.3 : 0.11;
    const row = Math.floor((y - top) / rowHeight);
    const col = Math.floor(x * cols);
    if (row < 0 || col < 0 || col >= cols) return null;
    return APPS[row * cols + col]?.name ?? null;
  }

  private endFor(id: string, call: Callbacks): void {
    for (const [streamId, device] of this.watches) {
      if (device !== id) continue;
      this.watches.delete(streamId);
      call.transient({
        kind: "device_stream_ended",
        stream_id: streamId,
        reason: { kind: "device_gone" },
      });
    }
  }

  private endAll(call: Callbacks): void {
    for (const streamId of [...this.watches.keys()]) {
      this.watches.delete(streamId);
      call.transient({
        kind: "device_stream_ended",
        stream_id: streamId,
        reason: { kind: "turned_off" },
      });
    }
  }

  private draw(device: DeviceSummary, call: Callbacks): void {
    if (this.disposed || !canDraw()) return;
    const streams = [...this.watches].filter(([, id]) => id === device.id).map(([s]) => s);
    if (streams.length === 0) return;
    const screen = this.screen(device.id);
    const canvas = document.createElement("canvas");
    const portrait = { w: 540, h: 1170 };
    canvas.width = screen.landscape ? portrait.h : portrait.w;
    canvas.height = screen.landscape ? portrait.w : portrait.h;
    const g = canvas.getContext("2d");
    if (!g) return;
    paint(g, canvas.width, canvas.height, device, screen);
    canvas.toBlob(
      (blob) => {
        if (!blob || this.disposed) return;
        void blob.arrayBuffer().then((buffer) => {
          const payload = new Uint8Array(buffer);
          this.seq += 1;
          for (const streamId of streams) {
            if (!this.watches.has(streamId)) continue;
            const frame = encodeBinaryFrame({
              kind: BinaryKind.DeviceFrame,
              streamId,
              seq: this.seq,
              payload,
            });
            call.binary(frame.buffer as ArrayBuffer);
          }
        });
      },
      "image/jpeg",
      0.86,
    );
  }
}

function roundRect(
  g: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  g.beginPath();
  g.roundRect(x, y, w, h, r);
  g.fill();
}

/** A plausible phone screen: home with an app grid, or an open app. */
function paint(
  g: CanvasRenderingContext2D,
  w: number,
  h: number,
  device: DeviceSummary,
  screen: Screen,
): void {
  const ios = device.platform === "ios";
  const s = Math.min(w, h) / 540;
  const font = (size: number, weight = 400) =>
    `${weight} ${Math.round(size * s)}px system-ui, -apple-system, "Segoe UI", sans-serif`;

  if (screen.app) {
    g.fillStyle = "#f7f8fa";
    g.fillRect(0, 0, w, h);
    g.fillStyle = "#ffffff";
    g.fillRect(0, 0, w, 150 * s);
    g.fillStyle = "#1f2430";
    g.font = font(34, 600);
    g.fillText(screen.app, 32 * s, 124 * s);
    g.fillStyle = "#e6e8ec";
    g.fillRect(0, 150 * s, w, 1.5 * s);
    for (let i = 0; i < 9; i += 1) {
      const y = 190 * s + i * 96 * s;
      if (y > h - 120 * s) break;
      g.fillStyle = "#dfe3ea";
      roundRect(g, 32 * s, y, 56 * s, 56 * s, 28 * s);
      g.fillStyle = "#2a2f3a";
      g.font = font(22, 500);
      g.fillText(`${screen.app} item ${i + 1}`, 108 * s, y + 24 * s);
      g.fillStyle = "#7a8190";
      g.font = font(18);
      g.fillText("Updated just now", 108 * s, y + 50 * s);
    }
  } else {
    const sky = g.createLinearGradient(0, 0, 0, h);
    sky.addColorStop(0, ios ? "#2b3a55" : "#1f3b4d");
    sky.addColorStop(1, ios ? "#131a29" : "#0f1d26");
    g.fillStyle = sky;
    g.fillRect(0, 0, w, h);
    g.fillStyle = "#ffffff";
    g.font = font(96, 300);
    g.fillText("12:30", 40 * s, (screen.landscape ? 170 : 250) * s);
    g.font = font(24, 500);
    g.fillStyle = "rgba(255,255,255,0.82)";
    g.fillText("Monday, December 14", 44 * s, (screen.landscape ? 210 : 296) * s);
    if (!ios) {
      const barY = (screen.landscape ? 0.82 : 0.86) * h;
      g.fillStyle = "rgba(255,255,255,0.92)";
      roundRect(g, 32 * s, barY, w - 64 * s, 72 * s, 36 * s);
      g.fillStyle = screen.typed ? "#1f2430" : "#7a8190";
      g.font = font(24);
      g.fillText(screen.typed || "Search", 72 * s, barY + 46 * s);
    }
    const cols = screen.landscape ? 6 : 4;
    const top = (screen.landscape ? 0.3 : 0.42) * h;
    const rowHeight = (screen.landscape ? 0.3 : 0.11) * h;
    const cell = w / cols;
    const icon = Math.min(cell * 0.56, rowHeight * 0.62);
    APPS.forEach((app, index) => {
      const row = Math.floor(index / cols);
      const col = index % cols;
      const cx = col * cell + cell / 2;
      const y = top + row * rowHeight;
      if (y + icon > h * 0.84) return;
      g.fillStyle = app.color;
      roundRect(g, cx - icon / 2, y, icon, icon, ios ? icon * 0.24 : icon / 2);
      g.fillStyle = "rgba(255,255,255,0.9)";
      g.font = font(18, 500);
      g.textAlign = "center";
      g.fillText(app.name, cx, y + icon + 26 * s);
      g.textAlign = "start";
    });
  }

  // Status bar.
  const dark = screen.app !== null;
  g.fillStyle = dark ? "#1f2430" : "#ffffff";
  g.font = font(20, 600);
  g.fillText("12:30", 28 * s, 40 * s);
  g.fillRect(w - 64 * s, 24 * s, 36 * s, 18 * s);
  // Navigation handle.
  g.fillStyle = dark ? "rgba(31,36,48,0.6)" : "rgba(255,255,255,0.7)";
  roundRect(g, w / 2 - 72 * s, h - 24 * s, 144 * s, 8 * s, 4 * s);

  if (screen.ripple) {
    const [x, y] = screen.ripple;
    g.fillStyle = dark ? "rgba(31,36,48,0.16)" : "rgba(255,255,255,0.28)";
    g.beginPath();
    g.arc(x * w, y * h, 44 * s, 0, Math.PI * 2);
    g.fill();
  }
}
