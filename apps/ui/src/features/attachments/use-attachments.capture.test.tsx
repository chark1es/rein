// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";

await ensureNamespaces(["composer"]);

// jsdom has no object URLs; image chips make one for their preview.
URL.createObjectURL = vi.fn(() => "blob:preview");
URL.revokeObjectURL = vi.fn();

/** Which client each upload was made with. */
const made = vi.hoisted(() => ({ clients: [] as unknown[], started: 0 }));
const FRONT = vi.hoisted(() => ({ name: "front" }));

vi.mock("@/lib/store/appStore", () => ({ getClient: () => FRONT }));

const toasts = vi.hoisted(() => ({ pushToast: vi.fn() }));
vi.mock("@/lib/toast", () => toasts);

vi.mock("./upload", async (original) => {
  const actual = await original<typeof import("./upload")>();
  class AttachmentUploader {
    mime = "image/png";
    constructor(client: unknown) {
      made.clients.push(client);
    }
    getSnapshot() {
      return {
        phase: "queued",
        totalBytes: 0,
        sentBytes: 0,
        blob: null,
        failure: null,
      };
    }
    subscribe() {
      return () => undefined;
    }
    start() {
      made.started += 1;
      return Promise.resolve();
    }
    cancel() {}
    retry() {
      return Promise.resolve();
    }
  }
  return { ...actual, AttachmentUploader };
});

const { addAttachmentFiles, clearAttachmentDrafts, useAttachmentDrafts } = await import(
  "./use-attachments"
);
const { MAX_ATTACHMENTS } = await import("./chunker");

let latest: ReturnType<typeof useAttachmentDrafts> | undefined;

function Probe({ trayKey, enabled = true }: { trayKey: string; enabled?: boolean }) {
  latest = useAttachmentDrafts(trayKey, { enabled, disabledReason: enabled ? null : "Offline" });
  return null;
}

afterEach(() => {
  cleanup();
  clearAttachmentDrafts(() => true);
  made.clients = [];
  made.started = 0;
  latest = undefined;
  toasts.pushToast.mockClear();
});

/** `count` small files named after `prefix`. */
function someFiles(count: number, prefix = "f"): File[] {
  return Array.from(
    { length: count },
    (_, index) => new File([new Uint8Array([index + 1])], `${prefix}-${index}.png`),
  );
}

/** The title of the last toast raised. */
function lastToastTitle(): string | undefined {
  return (toasts.pushToast.mock.calls.at(-1)?.[0] as { title?: string } | undefined)?.title;
}

describe("adding files from outside the composer", () => {
  it("uploads with the computer the files are for, not the one in front", () => {
    const bound = { name: "bound" };
    render(<Probe trayKey="tray-capture" />);
    const file = new File([new Uint8Array([1, 2, 3])], "window.png", { type: "image/png" });
    let keys: string[] = [];
    act(() => {
      keys = addAttachmentFiles("tray-capture", [file], bound as never);
    });
    expect(keys).toHaveLength(1);
    expect(made.clients).toEqual([bound]);
    expect(made.started).toBeGreaterThan(0);
    // The mounted composer shows the chip at once.
    expect(latest?.tasks.map((task) => task.file.name)).toEqual(["window.png"]);
    expect(latest?.tasks[0]?.key).toBe(keys[0]);
  });

  it("leaves out files past the tray's limit", () => {
    const files = Array.from(
      { length: MAX_ATTACHMENTS + 2 },
      (_, index) => new File([new Uint8Array([index + 1])], `f-${index}.png`),
    );
    const keys = addAttachmentFiles("tray-full", files, FRONT as never);
    expect(keys).toHaveLength(MAX_ATTACHMENTS);
    // The capture that did not fit is named, not dropped unseen.
    expect(lastToastTitle()).toBe("2 files were not attached");
    expect(addAttachmentFiles("tray-full", [files[0] as File], FRONT as never)).toEqual([]);
    expect(lastToastTitle()).toBe("1 file was not attached");
  });
});

describe("a full tray", () => {
  it("lets a long paste land in the box as text instead of vanishing", () => {
    render(<Probe trayKey="tray-paste" />);
    act(() => {
      latest?.addFiles(someFiles(MAX_ATTACHMENTS));
    });
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
    let attached = true;
    act(() => {
      attached = latest?.addPastedText("x".repeat(3_000)) ?? true;
    });
    // False: the composer lets the paste into the box.
    expect(attached).toBe(false);
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
  });

  it("still attaches a long paste while there is room", () => {
    render(<Probe trayKey="tray-paste-room" />);
    let attached = false;
    act(() => {
      attached = latest?.addPastedText("x".repeat(3_000)) ?? false;
    });
    expect(attached).toBe(true);
    expect(latest?.tasks).toHaveLength(1);
  });

  it("adds what fits from a drop and says how many were left out", () => {
    render(<Probe trayKey="tray-drop" />);
    act(() => {
      latest?.addFiles(someFiles(MAX_ATTACHMENTS - 1));
    });
    expect(toasts.pushToast).not.toHaveBeenCalled();
    let added = 0;
    act(() => {
      added = latest?.addFiles(someFiles(3, "drop")) ?? 0;
    });
    expect(added).toBe(1);
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
    expect(lastToastTitle()).toBe("2 files were not attached");
  });
});

describe("attachments off", () => {
  it("lets a long paste land in the box", () => {
    render(<Probe trayKey="tray-off" enabled={false} />);
    expect(latest?.addPastedText("x".repeat(3_000))).toBe(false);
  });
});
