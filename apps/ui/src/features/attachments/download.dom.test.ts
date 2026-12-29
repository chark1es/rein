// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import type { AttachmentId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import {
  blobExists,
  DOWNLOAD_IDLE_TIMEOUT_MS,
  DOWNLOAD_PIECE_BYTES,
  downloadBlob,
  downloadFile,
} from "./download";
import { BinaryKind, encodeFrame } from "./frames";

const file = { host: "host_1", workspace: "/work", path: "out/film.bin" };

/** A connection that answers `request` with `body` and whose frames the test sends. */
function connection(body: (send: (seq: number, payload: Uint8Array) => void) => unknown) {
  const listeners = new Set<(data: ArrayBuffer) => void>();
  const send = (seq: number, payload: Uint8Array, stream = 9) => {
    const frame = encodeFrame(BinaryKind.BlobChunk, stream, seq, payload);
    for (const listener of listeners) listener(frame.slice().buffer);
  };
  const request = vi.fn(async () => body(send));
  const client = {
    request,
    ownsDownload: () => true,
    bulkProgressAt: () => -Infinity,
    onBinary: (listener: (data: ArrayBuffer) => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    onSessionEnd: () => () => undefined,
    onStatus: () => () => undefined,
    getSnapshot: () => ({ status: "online", error: null }),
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

  it.each([4, 16])("keeps %i started streams alive between turns at 64 kbit/s", async (count) => {
    vi.useFakeTimers();
    let stream = 0;
    const { client, send } = connection(() => ({ ...reply(3), stream_id: ++stream }));
    const downloads = Array.from({ length: count }, () => downloadFile(client, file));
    for (let seq = 0; seq < 3; seq++) {
      for (let id = 1; id <= count; id++) {
        await vi.advanceTimersByTimeAsync(8_192);
        send(seq, new Uint8Array([id]), id);
      }
    }
    const results = await Promise.all(downloads);
    for (const [index, result] of results.entries()) {
      expect(result.bytes).toEqual(new Uint8Array(3).fill(index + 1));
    }
  });

  it("waits through a thread response occupying the same session", async () => {
    vi.useFakeTimers();
    const { client, send } = connection(() => reply(2));
    const progress = vi.spyOn(client, "bulkProgressAt");
    const download = downloadFile(client, file);
    await Promise.resolve();
    send(0, Uint8Array.of(1));
    for (let i = 0; i < 4; i++) {
      await vi.advanceTimersByTimeAsync(8_192);
      progress.mockReturnValue(Date.now());
    }
    await vi.advanceTimersByTimeAsync(8_192);
    send(1, Uint8Array.of(2));
    expect((await download).bytes).toEqual(Uint8Array.of(1, 2));
  });

  it("bounds a wait sustained only by thread fragments", async () => {
    vi.useFakeTimers();
    const { client } = connection(() => reply(1));
    const progress = vi.spyOn(client, "bulkProgressAt");
    const failed = expect(downloadFile(client, file)).rejects.toThrow(/stopped sending/);
    for (let i = 0; i < 12; i++) {
      await vi.advanceTimersByTimeAsync(10_000);
      progress.mockReturnValue(Date.now());
    }
    await failed;
  });

  it("adjusts the rotation when a second machine gets every other record", async () => {
    vi.useFakeTimers();
    let stream = 0;
    const a = connection(() => ({ ...reply(2), stream_id: ++stream }));
    const b = connection(() => reply(16));
    const first = Array.from({ length: 8 }, () => downloadFile(a.client, file));
    const second = downloadFile(b.client, file);
    for (let i = 0; i < 16; i++) {
      await vi.advanceTimersByTimeAsync(8_192);
      a.send(Math.floor(i / 8), Uint8Array.of(i), 1 + (i % 8));
      await vi.advanceTimersByTimeAsync(8_192);
      b.send(i, Uint8Array.of(i));
    }
    const results = await Promise.all(first);
    expect(results[0]?.bytes).toEqual(Uint8Array.of(0, 8));
    expect(results[7]?.bytes).toEqual(Uint8Array.of(7, 15));
    expect((await second).bytes).toHaveLength(16);
  });

  it("bounds sibling progress when a started download stops", async () => {
    vi.useFakeTimers();
    const { client, send } = connection(() => reply(2));
    const failed = expect(downloadFile(client, file)).rejects.toThrow(/stopped sending/);
    await Promise.resolve();
    send(0, new Uint8Array([1]));
    for (let i = 0; i < 12; i++) {
      await vi.advanceTimersByTimeAsync(10_000);
      send(i, new Uint8Array([2]), 10);
    }
    await failed;
  });

  it("keeps one workspace stream across multiple waits for transport capacity", async () => {
    vi.useFakeTimers();
    const { client, request, send } = connection(() => reply(3));
    const download = downloadFile(client, file);
    for (let seq = 0; seq < 3; seq += 1) {
      await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS - 1_000);
      send(seq, new Uint8Array([seq]));
    }
    expect((await download).bytes).toEqual(new Uint8Array([0, 1, 2]));
    expect(request).toHaveBeenCalledTimes(1);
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

type Ask = { id: string; range: { offset: number; length: number | null } | null };

/**
 * A daemon that holds `blob` and answers every `get_blob` range of it, on a
 * connection the test drops and brings back. It sends no byte by itself.
 */
function droppingDaemon(blob: Uint8Array) {
  const binary = new Set<(data: ArrayBuffer) => void>();
  const ends = new Set<() => void>();
  const statuses = new Set<(snapshot: unknown) => void>();
  const asked: Ask[] = [];
  let snapshot: Record<string, unknown> = { status: "online", error: null, nextRetryAt: null };
  let stream = 0;
  let seq = 0;
  let gone = false;
  const subscribe = <T>(set: Set<T>) => {
    return (listener: T) => {
      set.add(listener);
      return () => set.delete(listener);
    };
  };
  const status = (next: Record<string, unknown>) => {
    snapshot = { ...snapshot, ...next };
    for (const listener of [...statuses]) listener(snapshot);
  };
  const client = {
    ownsDownload: () => true,
    request: async (ask: Ask) => {
      asked.push(ask);
      if (gone) throw new ReinRequestError({ code: "not_found", message: "gone", hint: null });
      const offset = ask.range?.offset ?? 0;
      stream += 1;
      seq = 0;
      return {
        type: "blob",
        download: {
          id: ask.id,
          name: "a.png",
          mime: "image/png",
          size: Math.min(ask.range?.length ?? blob.length, blob.length - offset),
          offset,
          stream_id: stream,
          thumbnail: false,
        },
      };
    },
    onBinary: subscribe(binary),
    onSessionEnd: subscribe(ends),
    onStatus: subscribe(statuses),
    getSnapshot: () => snapshot,
  } as unknown as ReinClient;
  return {
    client,
    asked,
    status,
    /** Sends `blob[from, to)` as the next chunk of the newest stream. */
    send: (from: number, to: number) => {
      const frame = encodeFrame(BinaryKind.BlobChunk, stream, seq, blob.slice(from, to));
      seq += 1;
      for (const listener of [...binary]) listener(frame.slice().buffer);
    },
    /** Sends a chunk of a stream that is not the newest one's. */
    sendOther: () => {
      const frame = encodeFrame(BinaryKind.BlobChunk, 999, 0, new Uint8Array([1]));
      for (const listener of [...binary]) listener(frame.slice().buffer);
    },
    /** The daemon connection ends and the client starts dialling again. */
    drop: () => {
      for (const listener of [...ends]) listener();
      status({ status: "degraded", nextRetryAt: 1 });
    },
    back: () => status({ status: "online", nextRetryAt: null }),
    forget: () => {
      gone = true;
    },
  };
}

/** Lets every settled promise run on. */
const settle = async () => {
  for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
};

describe("a download whose connection drops", () => {
  const blob = new Uint8Array([10, 11, 12, 13, 14, 15]);
  const id = "att_1" as AttachmentId;

  it("asks only for the rest, from the exact byte, once connected again", async () => {
    const daemon = droppingDaemon(blob);
    const download = downloadBlob(daemon.client, id);
    await settle();
    daemon.send(0, 2);
    daemon.drop();
    await settle();
    expect(daemon.asked).toHaveLength(1);
    daemon.back();
    await settle();
    daemon.send(2, 5);
    daemon.drop();
    await settle();
    daemon.back();
    await settle();
    daemon.send(5, 6);
    expect((await download).bytes).toEqual(blob);
    expect(daemon.asked.map((ask) => ask.range)).toEqual([
      { offset: 0, length: DOWNLOAD_PIECE_BYTES },
      { offset: 2, length: DOWNLOAD_PIECE_BYTES },
      { offset: 5, length: DOWNLOAD_PIECE_BYTES },
    ]);
  });

  it("asks for a large original piece by piece, the next once the last is here", async () => {
    const large = new Uint8Array(DOWNLOAD_PIECE_BYTES * 2).map((_, index) => index % 251);
    const daemon = droppingDaemon(large);
    const download = downloadBlob(daemon.client, id);
    await settle();
    daemon.send(0, DOWNLOAD_PIECE_BYTES - 1);
    await settle();
    expect(daemon.asked).toHaveLength(1);
    daemon.send(DOWNLOAD_PIECE_BYTES - 1, DOWNLOAD_PIECE_BYTES);
    await settle();
    expect(daemon.asked).toHaveLength(2);
    daemon.send(DOWNLOAD_PIECE_BYTES, DOWNLOAD_PIECE_BYTES * 2);
    const { bytes } = await download;
    expect(bytes.length).toBe(large.length);
    expect(bytes.every((byte, index) => byte === large[index])).toBe(true);
    // It ends on a whole piece, so an empty one says that it is over.
    expect(daemon.asked.map((ask) => ask.range?.offset)).toEqual([
      0,
      DOWNLOAD_PIECE_BYTES,
      DOWNLOAD_PIECE_BYTES * 2,
    ]);
  });

  it("waits for its turn while bytes of other downloads keep coming", async () => {
    vi.useFakeTimers();
    const daemon = droppingDaemon(blob);
    const waiting = downloadBlob(daemon.client, id);
    const failed = expect(waiting).rejects.toThrow(/stopped sending/);
    await settle();
    await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS - 1_000);
    daemon.sendOther();
    await vi.advanceTimersByTimeAsync(2_000);
    let ended = false;
    void waiting.catch(() => {
      ended = true;
    });
    await settle();
    expect(ended).toBe(false);
    // Nothing at all comes any more.
    await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS * 2);
    await failed;
  });

  it("resumes a range inside that range", async () => {
    const daemon = droppingDaemon(blob);
    const download = downloadBlob(daemon.client, id, { range: { offset: 1, length: 4 } });
    await settle();
    daemon.send(1, 3);
    daemon.drop();
    daemon.back();
    await settle();
    daemon.send(3, 5);
    expect((await download).bytes).toEqual(blob.slice(1, 5));
    expect(daemon.asked[1]?.range).toEqual({ offset: 3, length: 2 });
  });

  it("starts a thumbnail over instead of joining two halves", async () => {
    const daemon = droppingDaemon(blob);
    const download = downloadBlob(daemon.client, id, { thumbnail: true });
    await settle();
    daemon.send(0, 2);
    daemon.drop();
    daemon.back();
    await settle();
    daemon.send(0, 6);
    expect((await download).bytes).toEqual(blob);
    // Whole again, whatever size it has now: never the old size's worth of it.
    expect(daemon.asked.map((ask) => ask.range)).toEqual([null, null]);
  });

  it("waits through a lost path without asking again, and stalls only once online", async () => {
    vi.useFakeTimers();
    const daemon = droppingDaemon(blob);
    const download = downloadBlob(daemon.client, id);
    const failed = expect(download).rejects.toThrow(/stopped sending/);
    await settle();
    daemon.send(0, 2);
    // Every path is down, but the session and its stream are kept.
    daemon.status({ status: "degraded" });
    await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS * 3);
    daemon.back();
    daemon.send(2, 4);
    await vi.advanceTimersByTimeAsync(DOWNLOAD_IDLE_TIMEOUT_MS);
    await failed;
    expect(daemon.asked).toHaveLength(1);
  });

  it("gives up when connection after connection brings no byte", async () => {
    const daemon = droppingDaemon(blob);
    const failed = expect(downloadBlob(daemon.client, id)).rejects.toThrow();
    for (let attempt = 0; attempt < 6; attempt += 1) {
      await settle();
      daemon.drop();
      daemon.back();
    }
    await failed;
    expect(daemon.asked).toHaveLength(4);
  });

  it("stops waiting when cancelled, or when no retry is coming", async () => {
    const daemon = droppingDaemon(blob);
    const controller = new AbortController();
    const cancelled = expect(
      downloadBlob(daemon.client, id, { signal: controller.signal }),
    ).rejects.toThrow(/cancelled/);
    await settle();
    daemon.drop();
    await settle();
    controller.abort();
    await cancelled;
    daemon.back();
    await settle();
    expect(daemon.asked).toHaveLength(1);

    const failed = expect(downloadBlob(daemon.client, id)).rejects.toThrow();
    await settle();
    daemon.drop();
    daemon.status({ status: "offline", nextRetryAt: null });
    await failed;
  });

  it("passes on that the blob was deleted meanwhile", async () => {
    const daemon = droppingDaemon(blob);
    const failed = expect(downloadBlob(daemon.client, id)).rejects.toMatchObject({
      proto: { code: "not_found" },
    });
    await settle();
    daemon.send(0, 2);
    daemon.forget();
    daemon.drop();
    daemon.back();
    await failed;
    expect(await blobExists(daemon.client, id)).toBe(false);
  });

  it("fails a workspace file at once: it may have changed since", async () => {
    const daemon = droppingDaemon(blob);
    const client = {
      ...daemon.client,
      request: async () => reply(6),
    } as unknown as ReinClient;
    const failed = expect(downloadFile(client, file)).rejects.toBeInstanceOf(ReinRequestError);
    await settle();
    daemon.drop();
    await failed;
  });

  it("asks again when the answer's own connection ended before its stream was read", async () => {
    const daemon = droppingDaemon(blob);
    const client = {
      ...daemon.client,
      ownsDownload: vi.fn((): boolean => true).mockReturnValueOnce(false),
    } as unknown as ReinClient;
    const download = downloadBlob(client, id);
    await settle();
    expect(daemon.asked.map((ask) => ask.range?.offset)).toEqual([0, 0]);
    daemon.send(0, 6);
    expect((await download).bytes).toEqual(blob);
  });

  it("fails a workspace file whose answer's connection already ended", async () => {
    const { client } = connection(() => reply(6));
    const gone = { ...client, ownsDownload: () => false } as unknown as ReinClient;
    await expect(downloadFile(gone, file)).rejects.toBeInstanceOf(ReinRequestError);
  });

  it("never joins bytes around a missing chunk", async () => {
    const { client } = connection((push) => {
      push(1, new Uint8Array([3]));
      return reply(5);
    });
    await expect(downloadFile(client, file)).rejects.toThrow(/stopped sending/);
  });
});
