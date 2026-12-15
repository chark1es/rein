import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { CaptureResult, WindowCaptureBridge } from "@/lib/platform/windowCapture";

/** Which computer is in front, and each connected computer's client. */
const world = vi.hoisted(() => ({
  front: "mac-a",
  clients: new Map<string, object>(),
}));

const store = vi.hoisted(() => ({
  pushToast: vi.fn(),
  navigate: vi.fn(),
  openNewThread: vi.fn(),
}));

const tray = vi.hoisted(() => ({
  addAttachmentFiles: vi.fn((_tray: string, files: readonly File[], _client: unknown) =>
    files.map((_, index) => `item-${index}`),
  ),
}));

vi.mock("@/lib/store/appStore", () => ({
  frontMachine: () => world.front,
  getClient: () => world.clients.get(world.front),
  clientFor: (key: string | null) => world.clients.get(key ?? world.front) ?? null,
  pushToast: store.pushToast,
  navigate: store.navigate,
  openNewThread: store.openNewThread,
}));

vi.mock("@/features/attachments/use-attachments", () => tray);

const { handleCaptureEvent, resetCaptureFlow } = await import("./flow");
const { registerCaptureSlot, resetCaptureSlots } = await import("./target");

const IMAGE = new Uint8Array([0x89, 0x50, 0x4e, 0x47]).buffer;

function bridge(result: Partial<CaptureResult> = {}): WindowCaptureBridge {
  const full: CaptureResult = {
    id: 7,
    app_name: "Terminal",
    window_title: "build",
    app_text: { state: "off" },
    image_bytes: 4,
    ...result,
  };
  return {
    status: vi.fn(),
    set: vi.fn(),
    request: vi.fn(),
    openSettings: vi.fn(),
    listen: vi.fn(),
    take: vi.fn(async (id: number) => (id === full.id ? full : null)),
    image: vi.fn(async () => IMAGE),
  } as unknown as WindowCaptureBridge;
}

function addedFiles(): File[] {
  return (tray.addAttachmentFiles.mock.calls[0]?.[1] ?? []) as File[];
}

beforeEach(() => {
  world.front = "mac-a";
  world.clients = new Map([
    ["mac-a", { name: "client-a" }],
    ["mac-b", { name: "client-b" }],
  ]);
});

afterEach(() => {
  resetCaptureFlow();
  resetCaptureSlots();
  vi.clearAllMocks();
  vi.useRealTimers();
});

describe("window capture flow", () => {
  it("adds the capture to the draft and computer that were in front when it started", async () => {
    const unregister = registerCaptureSlot({ trayKey: "tray-a", enabled: true, reason: null });
    const shell = bridge({
      app_text: { state: "included", text: "Error", truncated: false, timed_out: false },
    });
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    // Another composer takes the screen while the capture runs.
    unregister();
    registerCaptureSlot({ trayKey: "tray-other", enabled: true, reason: null });
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);

    expect(tray.addAttachmentFiles).toHaveBeenCalledTimes(1);
    const [trayKey, , client] = tray.addAttachmentFiles.mock.calls[0] ?? [];
    expect(trayKey).toBe("tray-a");
    expect(client).toBe(world.clients.get("mac-a"));
    expect(addedFiles().map((file) => file.name)).toEqual([
      "Terminal – build.png",
      "Terminal – build.txt",
    ]);
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "success", title: "Terminal window attached" }),
    );
  });

  it("adds nothing when another computer came to the front meanwhile", async () => {
    registerCaptureSlot({ trayKey: "tray-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    world.front = "mac-b";
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);

    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "error", title: "Capture not attached" }),
    );
  });

  it("adds nothing when the computer's connection was replaced meanwhile", async () => {
    registerCaptureSlot({ trayKey: "tray-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    world.clients.set("mac-a", { name: "client-a-reconnected" });
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("says why when the draft cannot take files", async () => {
    registerCaptureSlot({ trayKey: "tray-a", enabled: false, reason: "Mac A is offline." });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ description: "Mac A is offline." }),
    );
  });

  it("uses the binding the listener made when the event arrived", async () => {
    const shell = bridge();
    const binding = {
      slot: { trayKey: "tray-early", enabled: true, reason: null },
      bound: {
        trayKey: "tray-early",
        machine: "mac-a",
        client: world.clients.get("mac-a") as never,
      },
    };
    registerCaptureSlot({ trayKey: "tray-late", enabled: true, reason: null });
    await handleCaptureEvent({ phase: "started", id: 7 }, shell, binding);
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles.mock.calls[0]?.[0]).toBe("tray-early");
  });

  it("opens a draft when none was on screen and attaches to the one opened", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    // The person picks a project; its draft's composer registers.
    world.front = "mac-b";
    registerCaptureSlot({ trayKey: "tray-new", enabled: true, reason: null });
    await ready;
    const [trayKey, , client] = tray.addAttachmentFiles.mock.calls[0] ?? [];
    expect(trayKey).toBe("tray-new");
    expect(client).toBe(world.clients.get("mac-b"));
  });

  it("gives up when no draft is opened in time", async () => {
    vi.useFakeTimers();
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.advanceTimersByTimeAsync(2 * 60 * 1000 + 1);
    await ready;
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Capture not attached" }),
    );
  });

  it("does nothing for a capture a newer one replaced", async () => {
    registerCaptureSlot({ trayKey: "tray-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 3 }, shell);
    await handleCaptureEvent({ phase: "ready", id: 3 }, shell);
    expect(shell.image).not.toHaveBeenCalled();
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("reports failures, stays quiet when the picker was closed, and links Settings", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "failed", id: 1, error: "cancelled" }, shell);
    expect(store.pushToast).not.toHaveBeenCalled();

    await handleCaptureEvent({ phase: "failed", id: 2, error: "screen_permission" }, shell);
    const toast = store.pushToast.mock.calls[0]?.[0];
    expect(toast).toMatchObject({
      variant: "error",
      title: "rein needs Screen Recording permission to capture windows.",
    });
    toast.action.onClick();
    expect(store.navigate).toHaveBeenCalledWith(
      expect.objectContaining({ path: "/settings/capture" }),
    );

    await handleCaptureEvent({ phase: "failed", id: 3, error: "own_window" }, shell);
    expect(store.pushToast.mock.calls[1]?.[0]).toMatchObject({ variant: "info" });
  });
});
