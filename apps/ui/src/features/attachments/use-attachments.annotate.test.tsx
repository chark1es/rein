// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const uploads = vi.hoisted(() => ({ made: [] as Array<{ file: File; cancelled: boolean }> }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ onBinary: () => () => undefined }),
}));

vi.mock("./upload", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./upload")>();
  /** An upload that never reaches the daemon; the test only watches it start and stop. */
  class FakeUploader {
    readonly record: { file: File; cancelled: boolean };
    constructor(
      _client: unknown,
      readonly file: File,
    ) {
      this.record = { file, cancelled: false };
      uploads.made.push(this.record);
    }
    get mime() {
      return this.file.type;
    }
    getSnapshot() {
      return {
        phase: this.record.cancelled ? "cancelled" : "uploading",
        uploadId: null,
        streamId: null,
        chunkSize: 0,
        nextSeq: 0,
        sentBytes: 0,
        totalBytes: this.file.size,
        digest: null,
        blob: null,
        failure: null,
      };
    }
    subscribe() {
      return () => undefined;
    }
    start() {
      return new Promise(() => undefined);
    }
    cancel() {
      this.record.cancelled = true;
    }
  }
  return { ...actual, AttachmentUploader: FakeUploader };
});

import type { Mark } from "./annotation";
import { MAX_ATTACHMENT_BYTES } from "./chunker";
import {
  clearAttachmentDrafts,
  replaceAttachmentFile,
  useAttachmentDrafts,
} from "./use-attachments";

await ensureNamespaces(["composer"]);

let latest: ReturnType<typeof useAttachmentDrafts> | undefined;

function Probe() {
  latest = useAttachmentDrafts("thread_annotate", { enabled: true, disabledReason: null });
  return null;
}

beforeAll(() => {
  URL.createObjectURL ??= () => "blob:preview";
  URL.revokeObjectURL ??= () => undefined;
});

afterEach(() => {
  clearAttachmentDrafts(() => true);
  cleanup();
  latest = undefined;
  uploads.made.length = 0;
});

const mark: Mark = {
  kind: "arrow",
  color: "#e5484d",
  width: 3,
  from: { x: 0, y: 0 },
  to: { x: 40, y: 40 },
};

describe("drawing on an attached image", () => {
  it("swaps the chip's file in place, keeps the original, and Restore brings it back", () => {
    render(<Probe />);
    const original = new File([new Uint8Array([1, 2, 3])], "shot.jpg", { type: "image/jpeg" });
    const other = new File(["notes"], "notes.txt", { type: "text/plain" });
    act(() => latest?.addFiles([original, other]));
    const key = latest?.tasks[0]?.key ?? "";
    expect(uploads.made).toHaveLength(2);

    const drawn = new File([new Uint8Array([9, 9])], "shot.png", { type: "image/png" });
    act(() => {
      expect(replaceAttachmentFile(key, drawn, { original, marks: [mark] })).toBe(true);
    });

    const [chip, untouched] = latest?.tasks ?? [];
    expect(chip?.key).toBe(key);
    expect(chip?.file).toBe(drawn);
    expect(chip?.annotation?.original).toBe(original);
    expect(chip?.annotation?.marks).toEqual([mark]);
    expect(untouched?.file).toBe(other);
    // The picked file's upload stops; the drawn one uploads instead.
    expect(uploads.made[0]?.cancelled).toBe(true);
    expect(uploads.made.at(-1)?.file).toBe(drawn);

    act(() => {
      replaceAttachmentFile(key, original, null);
    });
    expect(latest?.tasks[0]?.file).toBe(original);
    expect(latest?.tasks[0]?.annotation).toBeUndefined();
    expect(latest?.tasks).toHaveLength(2);
  });

  it("keeps the chip and its Restore when the drawn copy is too large to send", () => {
    render(<Probe />);
    const original = new File([new Uint8Array([1, 2, 3])], "shot.jpg", { type: "image/jpeg" });
    act(() => latest?.addFiles([original]));
    const key = latest?.tasks[0]?.key ?? "";
    const first = new File([new Uint8Array([9, 9])], "shot.png", { type: "image/png" });
    act(() => {
      replaceAttachmentFile(key, first, { original, marks: [mark] });
    });
    const uploadsBefore = uploads.made.length;

    const huge = new File([new Uint8Array([1])], "shot.png", { type: "image/png" });
    Object.defineProperty(huge, "size", { value: MAX_ATTACHMENT_BYTES + 1 });
    let swapped = true;
    act(() => {
      swapped = replaceAttachmentFile(key, huge, { original, marks: [mark, mark] });
    });

    expect(swapped).toBe(false);
    const chip = latest?.tasks[0];
    expect(chip?.file).toBe(first);
    expect(chip?.invalid).toBeFalsy();
    expect(chip?.annotation?.original).toBe(original);
    expect(chip?.annotation?.marks).toEqual([mark]);
    // The working upload keeps going; nothing new starts.
    expect(uploads.made.at(-1)?.cancelled).toBe(false);
    expect(uploads.made).toHaveLength(uploadsBefore);
  });

  it("does nothing for a chip that is gone", () => {
    render(<Probe />);
    const file = new File(["x"], "x.png", { type: "image/png" });
    expect(replaceAttachmentFile("att-missing", file, null)).toBe(false);
  });
});
