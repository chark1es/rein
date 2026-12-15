import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { CaptureResult, WindowCaptureBridge } from "@/lib/platform/windowCapture";

/** Which computer is in front, each connected computer's client, and the store's UI. */
const world = vi.hoisted(() => ({
  front: "mac-a",
  clients: new Map<string, object>(),
  online: new Set<string>(),
  /** Hosts online on every connected computer. */
  hostsOnline: new Set<string>(),
  ui: {
    newThreadOpen: false,
    newThreadChooserOpen: false,
    addProjectOpen: false,
    newThreadPreset: null as object | null,
  },
  storeListeners: new Set<() => void>(),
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
  sliceFor: (key: string) => ({
    connection: { status: world.online.has(key) ? "online" : "offline" },
    hosts: Object.fromEntries(
      [...world.hostsOnline].map((host) => [host, { host_id: host, online: true, enabled: true }]),
    ),
  }),
  getState: () => ({ ui: world.ui }),
  store: {
    subscribe: (listener: () => void) => {
      world.storeListeners.add(listener);
      return () => world.storeListeners.delete(listener);
    },
  },
  pushToast: store.pushToast,
  navigate: store.navigate,
  openNewThread: store.openNewThread,
}));

vi.mock("@/features/attachments/use-attachments", () => tray);

const { handleCaptureEvent, resetCaptureFlow } = await import("./flow");
const { chooserOpened, reportAddOpened, reportAdded, reportChooser } = await import(
  "@/features/newThread/chooserOutcome"
);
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

/** The store changed: its subscribers hear it. */
function changed(patch: Partial<typeof world.ui>): void {
  Object.assign(world.ui, patch);
  for (const listener of [...world.storeListeners]) listener();
}

beforeEach(() => {
  world.front = "mac-a";
  world.clients = new Map([
    ["mac-a", { name: "client-a" }],
    ["mac-b", { name: "client-b" }],
  ]);
  world.online = new Set(["mac-a", "mac-b"]);
  world.hostsOnline = new Set(["host-a"]);
  world.ui = {
    newThreadOpen: false,
    newThreadChooserOpen: false,
    addProjectOpen: false,
    newThreadPreset: null,
  };
  world.storeListeners.clear();
  // The store's openNewThread() with no target opens the chooser.
  store.openNewThread.mockImplementation(() => {
    chooserOpened();
    changed({ newThreadChooserOpen: true });
  });
});

afterEach(() => {
  resetCaptureFlow();
  resetCaptureSlots();
  vi.clearAllMocks();
  vi.useRealTimers();
});

describe("window capture flow", () => {
  it("adds the capture to the draft and computer that were in front when it started", async () => {
    const unregister = registerCaptureSlot({
      trayKey: "tray-a",
      host: "host-a",
      enabled: true,
      reason: null,
    });
    const shell = bridge({
      app_text: { state: "included", text: "Error", truncated: false, timed_out: false },
    });
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    // Another composer takes the screen while the capture runs.
    unregister();
    registerCaptureSlot({ trayKey: "tray-other", host: "host-a", enabled: true, reason: null });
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
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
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
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    world.clients.set("mac-a", { name: "client-a-reconnected" });
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("says why when the draft cannot take files", async () => {
    registerCaptureSlot({
      trayKey: "tray-a",
      host: "host-a",
      enabled: false,
      reason: "Mac A is offline.",
    });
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
      slot: { trayKey: "tray-early", host: "host-a", enabled: true, reason: null },
      bound: {
        trayKey: "tray-early",
        host: "host-a",
        machine: "mac-a",
        client: world.clients.get("mac-a") as never,
      },
    };
    registerCaptureSlot({ trayKey: "tray-late", host: "host-a", enabled: true, reason: null });
    await handleCaptureEvent({ phase: "started", id: 7 }, shell, binding);
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles.mock.calls[0]?.[0]).toBe("tray-early");
  });

  it("adds nothing when the bound host went offline while its computer stayed connected", async () => {
    const shell = bridge();
    // Settings is on screen: the capture waits on the chooser (Wayland's
    // picker is the same wait on the shell's side).
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    const picked = { host: "host-a", workspace: "~/site" };
    changed({ newThreadOpen: true, newThreadPreset: picked });
    reportChooser({ kind: "picked", selection: picked });
    // The host alone disconnects; the daemon stays connected.
    world.hostsOnline.delete("host-a");
    registerCaptureSlot({
      trayKey: "tray-new",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: picked,
      ready: true,
    });
    await ready;
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        description: "The computer or host it was for changed or went offline.",
      }),
    );
  });

  it("adds nothing when a thread's host went offline while the capture ran", async () => {
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    world.hostsOnline.delete("host-a");
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("adds nothing when the computer went offline on the same connection", async () => {
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    world.online.delete("mac-a");
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        description: "The computer or host it was for changed or went offline.",
      }),
    );
  });

  it("adds nothing for a capture this view never saw start", async () => {
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(shell.take).not.toHaveBeenCalled();
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Capture not attached" }),
    );
  });

  it("opens the chooser and attaches to the draft picked there, once it can take files", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    // The person picks a project on Mac B; its draft opens there.
    const picked = { host: "host-b", workspace: "~/site" };
    world.front = "mac-b";
    changed({ newThreadOpen: true, newThreadPreset: picked });
    reportChooser({ kind: "picked", selection: picked });
    changed({ newThreadChooserOpen: false });
    // Its first render has no host yet, then it shows the project.
    registerCaptureSlot({
      trayKey: "tray-blank",
      host: "host-a",
      enabled: false,
      reason: "Pick a host first.",
      selection: picked,
      ready: false,
    });
    registerCaptureSlot({
      trayKey: "tray-new",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: picked,
      ready: true,
    });
    await ready;
    expect(tray.addAttachmentFiles).toHaveBeenCalledTimes(1);
    const [trayKey, , client] = tray.addAttachmentFiles.mock.calls[0] ?? [];
    expect(trayKey).toBe("tray-new");
    expect(client).toBe(world.clients.get("mac-b"));
  });

  it("keeps waiting through Add project… and takes the draft it continues into", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    // As the store does it: the chooser closes, then Add project opens, in
    // two updates its subscribers each hear.
    reportChooser({ kind: "adding" });
    reportChooser({ kind: "dismissed" });
    changed({ newThreadChooserOpen: false });
    reportAddOpened(4);
    changed({ addProjectOpen: true });
    const added = { host: "host-a", workspace: "~/new" };
    changed({ addProjectOpen: false });
    changed({ newThreadOpen: true, newThreadPreset: added });
    reportAdded(4, added);
    registerCaptureSlot({
      trayKey: "tray-added",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: added,
      ready: true,
    });
    await ready;
    expect(tray.addAttachmentFiles.mock.calls[0]?.[0]).toBe("tray-added");
  });

  it("never takes a draft another device or screen opened as the pick", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    // A new preset appears without the chooser saying it picked it.
    const unrelated = { host: "host-a", workspace: "~/private" };
    changed({ newThreadOpen: true, newThreadPreset: unrelated });
    registerCaptureSlot({
      trayKey: "tray-unrelated",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: unrelated,
      ready: true,
    });
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    // Then the person cancels: the wait ends with nothing.
    reportChooser({ kind: "dismissed" });
    await ready;
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("attaches nothing when Add project closes without opening a draft", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    reportChooser({ kind: "adding" });
    reportAddOpened(4);
    reportAdded(4, null);
    await ready;
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ description: "The project chooser closed without a pick." }),
    );
  });

  it("never continues into a later, separate Add project after its own closed unheard", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    reportChooser({ kind: "adding" });
    reportAddOpened(4);
    // Opening 4 went away without a close the wait heard; the sidebar then
    // opens Add project again and adds a project into a draft.
    reportAddOpened(5);
    const other = { host: "host-a", workspace: "~/sidebar" };
    changed({ newThreadOpen: true, newThreadPreset: other });
    reportAdded(5, other);
    registerCaptureSlot({
      trayKey: "tray-sidebar",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: other,
      ready: true,
    });
    await ready;
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
  });

  it("attaches nothing when the chooser closes without a pick", async () => {
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    reportChooser({ kind: "dismissed" });
    changed({ newThreadChooserOpen: false });
    await ready;
    // A draft opened later is not the one this capture waited for.
    const later = { host: "host-a", workspace: "~/private" };
    changed({ newThreadOpen: true, newThreadPreset: later });
    registerCaptureSlot({
      trayKey: "tray-later",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: later,
      ready: true,
    });
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ description: "The project chooser closed without a pick." }),
    );
  });

  it("drops app text turned off after the capture was taken", async () => {
    const shell = bridge({
      app_text: { state: "included", text: "secret", truncated: false, timed_out: false },
    });
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    const ready = handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    await vi.waitFor(() => expect(store.openNewThread).toHaveBeenCalledTimes(1));
    await handleCaptureEvent({ phase: "revoked", capture: false, text: true }, shell);
    const picked = { host: "host-a", workspace: "~/site" };
    changed({ newThreadOpen: true, newThreadPreset: picked });
    reportChooser({ kind: "picked", selection: picked });
    changed({ newThreadChooserOpen: false });
    registerCaptureSlot({
      trayKey: "tray-new",
      host: "host-a",
      enabled: true,
      reason: null,
      selection: picked,
      ready: true,
    });
    await ready;
    expect(addedFiles().map((file) => file.name)).toEqual(["Terminal – build.png"]);
    expect(store.pushToast).toHaveBeenLastCalledWith(
      expect.objectContaining({
        variant: "success",
        description: "App text was turned off, so only the picture was attached.",
      }),
    );
  });

  it("says once that a running capture was dropped when capture is turned off", async () => {
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
    const shell = bridge();
    await handleCaptureEvent({ phase: "started", id: 7 }, shell);
    await handleCaptureEvent({ phase: "revoked", capture: true, text: false }, shell);
    // The shell drops it and says so; the view already did.
    await handleCaptureEvent({ phase: "failed", id: 7, error: "turned_off" }, shell);
    await handleCaptureEvent({ phase: "ready", id: 7 }, shell);
    expect(tray.addAttachmentFiles).not.toHaveBeenCalled();
    expect(store.pushToast).toHaveBeenCalledTimes(2);
    expect(store.pushToast.mock.calls.map((call) => call[0].description)).toEqual([
      "Window capture was turned off.",
      "rein wasn't ready when the capture started, so it can't tell which draft it was for.",
    ]);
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
      expect.objectContaining({
        title: "Capture not attached",
        description: "No project was picked in time.",
      }),
    );
  });

  it("does nothing for a capture a newer one replaced", async () => {
    registerCaptureSlot({ trayKey: "tray-a", host: "host-a", enabled: true, reason: null });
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
