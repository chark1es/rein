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

function Probe({ trayKey }: { trayKey: string }) {
  latest = useAttachmentDrafts(trayKey, { enabled: true, disabledReason: null });
  return null;
}

afterEach(() => {
  cleanup();
  clearAttachmentDrafts(() => true);
  made.clients = [];
  made.started = 0;
  latest = undefined;
});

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
    expect(addAttachmentFiles("tray-full", [files[0] as File], FRONT as never)).toEqual([]);
  });
});
