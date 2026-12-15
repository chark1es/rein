/**
 * A stand-in for the desktop shell's window capture, loaded only in
 * development builds with `?mock=1&capture=<kind>` (`captureFixtureKind`).
 * It answers like the shell does on each platform so screenshots and manual
 * checks can see every state:
 *
 * - `mac`: macOS, off, Screen Recording and Accessibility not yet allowed;
 * - `mac-on`: macOS, on, both allowed, app text on;
 * - `mac-stuck`: macOS, off, an earlier shortcut that would not let go;
 * - `windows`, `wayland`, `x11`: those platforms, off;
 * - `wayland-on`: Wayland, on, the desktop bound the shortcut;
 * - `wayland-pending`: Wayland, on, the desktop has not answered yet;
 * - `wayland-clash`: Wayland, on, the desktop bound Ctrl+Alt+M, which rein
 *   uses to choose a model;
 *
 * The macOS kinds show ⌘ keycaps only where `navigator.platform` says Mac;
 * the screenshot script sets it for them.
 *
 * Adding `&captureshot=1` fires one demo capture shortly after the app
 * listens: a picture of a terminal window drawn here, with its app text.
 * Nothing leaves the page.
 */

import type {
  CaptureEvent,
  CapturePlatform,
  CaptureResult,
  CaptureStatus,
  WindowCaptureBridge,
} from "./windowCapture";
import { DEFAULT_CAPTURE_SHORTCUT } from "./windowCapture";

const DEMO_APP = "Terminal";
const DEMO_TITLE = "npm run dev — ~/projects/site";
const DEMO_LINES = [
  "$ npm run dev",
  "> site@0.4.0 dev",
  "> vite --port 5173",
  "",
  "  VITE v6.2.0  ready in 412 ms",
  "  ➜  Local:   http://localhost:5173/",
  "",
  "[vite] page reload src/routes/pricing.tsx",
  '✘ [ERROR] Could not resolve "./PlanCard"',
  "    src/routes/pricing.tsx:4:21:",
  '      4 │ import { PlanCard } from "./PlanCard";',
];

function initialStatus(kind: string): CaptureStatus {
  const on = kind === "mac-on" || kind.startsWith("wayland-");
  const platform: CapturePlatform =
    kind === "windows"
      ? "windows"
      : kind === "wayland" || kind.startsWith("wayland-")
        ? "wayland"
        : kind === "x11"
          ? "x11"
          : "macos";
  const mac = platform === "macos";
  return {
    platform,
    supported: platform !== "x11",
    settings: {
      enabled: on,
      include_app_text: on && platform !== "wayland",
      shortcut: DEFAULT_CAPTURE_SHORTCUT,
    },
    registrar:
      mac || platform === "windows" ? "system" : platform === "wayland" ? "portal" : "none",
    shortcut_error: null,
    shortcut_stuck: kind === "mac-stuck",
    portal:
      kind === "wayland-on"
        ? { state: "bound", trigger: "Ctrl+Shift+Alt+C", chord: "mod+shift+alt+c", verified: true }
        : kind === "wayland-clash"
          ? { state: "bound", trigger: "Ctrl+Alt+M", chord: "mod+alt+m", verified: true }
          : kind === "wayland-pending"
            ? { state: "pending" }
            : null,
    screen_recording: mac ? (on ? "granted" : "denied") : "not_needed",
    accessibility: mac ? (on ? "granted" : "denied") : "not_needed",
  };
}

/** A terminal window, drawn the way a capture of one looks. */
async function demoPicture(): Promise<ArrayBuffer> {
  const width = 960;
  const height = 560;
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (!context) return new ArrayBuffer(0);
  context.fillStyle = "#1e1f22";
  context.fillRect(0, 0, width, height);
  context.fillStyle = "#2b2d31";
  context.fillRect(0, 0, width, 36);
  for (const [index, color] of ["#ff5f57", "#febc2e", "#28c840"].entries()) {
    context.fillStyle = color;
    context.beginPath();
    context.arc(20 + index * 20, 18, 6, 0, Math.PI * 2);
    context.fill();
  }
  context.fillStyle = "#a1a1aa";
  context.font = "13px -apple-system, system-ui, sans-serif";
  context.textAlign = "center";
  context.fillText(DEMO_TITLE, width / 2, 23);
  context.textAlign = "left";
  context.font = "15px ui-monospace, SFMono-Regular, Menlo, monospace";
  DEMO_LINES.forEach((line, index) => {
    context.fillStyle = line.startsWith("✘")
      ? "#f87171"
      : line.includes("➜")
        ? "#4ade80"
        : "#e4e4e7";
    context.fillText(line, 24, 72 + index * 24);
  });
  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  return blob ? blob.arrayBuffer() : new ArrayBuffer(0);
}

export function fixtureBridge(kind: string): WindowCaptureBridge {
  let status = initialStatus(kind);
  const listeners = new Set<(event: CaptureEvent) => void>();
  let shot: { result: CaptureResult; image: ArrayBuffer } | null = null;
  const fire = async () => {
    const id = 1;
    for (const listener of listeners) listener({ phase: "started", id });
    const image = await demoPicture();
    shot = {
      image,
      result: {
        id,
        app_name: DEMO_APP,
        window_title: DEMO_TITLE,
        app_text: {
          state: "included",
          text: DEMO_LINES.filter(Boolean).join("\n"),
          truncated: false,
          timed_out: false,
        },
        image_bytes: image.byteLength,
      },
    };
    for (const listener of listeners) listener({ phase: "ready", id });
  };
  const wantsShot = new URLSearchParams(window.location.search).get("captureshot") === "1";
  return {
    status: async () => status,
    set: async (settings) => {
      status = { ...status, settings };
      return status;
    },
    request: async (permission) => {
      status =
        permission === "screen_recording"
          ? { ...status, screen_recording: "granted" }
          : { ...status, accessibility: "granted" };
      return status;
    },
    openSettings: async () => undefined,
    take: async (id) => (shot && shot.result.id === id ? shot.result : null),
    image: async (id) => {
      const taken = shot && shot.result.id === id ? shot.image : new ArrayBuffer(0);
      shot = null;
      return taken;
    },
    listen: async (listener) => {
      listeners.add(listener);
      if (wantsShot && listeners.size === 1) setTimeout(() => void fire(), 1500);
      return () => listeners.delete(listener);
    },
    onStatus: async () => () => undefined,
  };
}
