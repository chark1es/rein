// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import type { AttachmentId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { DOWNLOAD_IDLE_TIMEOUT_MS, downloadBlob, downloadFile } from "./download";
import { BinaryKind, encodeFrame } from "./frames";

const file = { host: "host_1", workspace: "/work", path: "out/film.bin" };

/** A connection that answers `request` with `body` and whose frames the test sends. */
function connection(body: (send: (seq: number, payload: Uint8Array) => void) => unknown) {
  const listeners = new Set<(data: ArrayBuffer) => void>();
  const send = (seq: number, payload: Uint8Array) => {
    const frame = encodeFrame(BinaryKind.BlobChunk, 9, seq, payload);
    for (const listener of listeners) listener(frame.slice().buffer);
  };
  const request = vi.fn(async () => body(send));
  const client = {
    request,
    onBinary: (listener: (data: ArrayBuffer) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  } as unknown as ReinClient;
  return { client, request, send };
}

const reply = (size: number) => ({ type: "fs_download", name: "film.bin", size, stream_id: 9 });

afterEach(() => vi.useRealTimers());

describe("downloading a workspace file (ADR-256)", () => {
  it("joins chunks that overtake the reply with the ones after it", async () => {
    const { client, request, send } = connection((push) => {
      push(0, new Uint8Array([1, 2]));
      push(1, new Uint8Array([3]));
      return reply(5);
    });
    const download = downloadFile(client, file);
    await vi.waitFor(() => expect(request).toHaveBeenCalled());
    await Promise.resolve();
    send(2, new Uint8Array([4, 5]));
    expect(await download).toEqual({ name: "film.bin", bytes: new Uint8Array([1, 2, 3, 4, 5]) });
    expect(request).toHaveBeenCalledWith({ type: "fs_download", ...file });
  });

  it("finishes when every chunk overtook the reply, and for an empty file", async () => {
    const whole = connection((push) => {
      push(0, new Uint8Array([7]));
      return reply(1);
    });
    expect((await downloadFile(whole.client, file)).bytes).toEqual(new Uint8Array([7]));
    const empty = connection(() => reply(0));
    expect((await downloadFile(empty.client, file)).bytes).toHaveLength(0);
  });

  it("fails when the daemon ends the stream early", async () => {
    const { client } = connection((push) => {
      push(0, new Uint8Array([1]));
      push(1, new Uint8Array(0));
      return reply(5);
    });
    await expect(downloadFile(client, file)).rejects.toThrow(/stopped sending/);
  });

  it("fails when nothing arrives any more", async () => {
    vi.useFakeTimers();
    const { client } = connection(() => reply(5));
    const download = expect(downloadFile(client, file)).rejects.toThrow(/stopped sending/);
    await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS);
    await download;
  });

  it("collects an attachment through the same stream", async () => {
    const { client } = connection((push) => {
      push(0, new Uint8Array([1, 2]));
      return {
        type: "blob",
        download: {
          id: "att_1",
          name: "a.png",
          mime: "image/png",
          size: 2,
          offset: 0,
          stream_id: 9,
          thumbnail: false,
        },
      };
    });
    expect(await downloadBlob(client, "att_1" as AttachmentId)).toEqual({
      bytes: new Uint8Array([1, 2]),
      mime: "image/png",
      name: "a.png",
      thumbnail: false,
    });
  });
});
