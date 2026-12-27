import { afterEach, describe, expect, it, vi } from "vitest";

import {
  BinaryKind,
  BinaryRouter,
  type BinarySource,
  binaryRouterFor,
  encodeFrame,
  FRAME_BUFFER_LIMITS,
} from "./frames";

const bytes = (length: number) => new Uint8Array(length).fill(7);

/** A connection whose binary messages the test sends by hand. */
function fakeClient(): BinarySource & { send: (frame: Uint8Array) => void; listeners: number } {
  const listeners = new Set<(data: ArrayBuffer) => void>();
  return {
    onBinary(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    send(frame) {
      for (const listener of listeners) listener(frame.slice().buffer);
    },
    get listeners() {
      return listeners.size;
    },
  };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("BinaryRouter", () => {
  it("never holds terminal output nobody listens to", () => {
    const router = new BinaryRouter();
    for (let seq = 0; seq < 5_000; seq += 1) {
      router.push(encodeFrame(BinaryKind.PtyOutput, 3, seq, bytes(64)));
      router.push(encodeFrame(BinaryKind.PtySnapshot, 3, seq, bytes(64)));
    }
    expect(router.heldCount()).toEqual({ streams: 0, frames: 0, bytes: 0 });
  });

  it("holds a blob chunk that overtakes its reply and hands it to the first listener", () => {
    const router = new BinaryRouter();
    router.push(encodeFrame(BinaryKind.BlobChunk, 9, 0, bytes(4)));
    const seen: number[] = [];
    router.listen(9, (frame) => seen.push(frame.seq));
    expect(seen).toEqual([0]);
    expect(router.heldCount().frames).toBe(0);
  });

  it("bounds what unclaimed streams hold across every stream", () => {
    const router = new BinaryRouter();
    for (let stream = 1; stream <= 50; stream += 1) {
      for (let seq = 0; seq < 200; seq += 1) {
        router.push(encodeFrame(BinaryKind.BlobChunk, stream, seq, bytes(16)));
      }
    }
    const held = router.heldCount();
    expect(held.frames).toBeLessThanOrEqual(FRAME_BUFFER_LIMITS.totalFrames);
    expect(held.bytes).toBeLessThanOrEqual(FRAME_BUFFER_LIMITS.totalBytes);
  });

  it("bounds held bytes, dropping the oldest first", () => {
    const router = new BinaryRouter(Date.now, { ...FRAME_BUFFER_LIMITS, totalBytes: 1_000 });
    for (let seq = 0; seq < 20; seq += 1) {
      router.push(encodeFrame(BinaryKind.BlobChunk, 1, seq, bytes(100)));
    }
    expect(router.heldCount().bytes).toBe(1_000);
    const seen: number[] = [];
    router.listen(1, (frame) => seen.push(frame.seq));
    expect(seen).toEqual([10, 11, 12, 13, 14, 15, 16, 17, 18, 19]);
  });

  it("forgets unclaimed frames after their time is up, even with no new frame", () => {
    vi.useFakeTimers();
    const router = new BinaryRouter();
    router.push(encodeFrame(BinaryKind.Ack, 4, 0));
    expect(router.heldCount().frames).toBe(1);
    vi.advanceTimersByTime(FRAME_BUFFER_LIMITS.ttlMs + 1);
    expect(router.heldCount()).toEqual({ streams: 0, frames: 0, bytes: 0 });
    expect(vi.getTimerCount()).toBe(0);
  });

  it("drops a stream's leftovers when its transfer closes", () => {
    const router = new BinaryRouter();
    const off = router.listen(5, () => undefined);
    off();
    // Chunks still in flight after the download ended.
    router.push(encodeFrame(BinaryKind.BlobChunk, 5, 1, bytes(8)));
    expect(router.heldCount().frames).toBe(1);
    router.close(5);
    expect(router.heldCount()).toEqual({ streams: 0, frames: 0, bytes: 0 });
  });
});

describe("a stream that is over", () => {
  it("holds none of the chunks still coming for a closed download", () => {
    const router = new BinaryRouter();
    router.listen(5, () => undefined)();
    router.close(5);
    router.push(encodeFrame(BinaryKind.BlobChunk, 5, 1, bytes(8)));
    expect(router.heldCount().frames).toBe(0);
    // An upload goes on with the same stream after a retry.
    router.push(encodeFrame(BinaryKind.Ack, 5, 1));
    expect(router.heldCount().frames).toBe(1);
  });

  it("forgets every stream with its connection: the next one numbers them anew", () => {
    const ends = new Set<() => void>();
    const client = {
      ...fakeClient(),
      onSessionEnd: (listener: () => void) => {
        ends.add(listener);
        return () => ends.delete(listener);
      },
    };
    const router = binaryRouterFor(client);
    router.close(1);
    router.push(encodeFrame(BinaryKind.BlobChunk, 2, 0, bytes(8)));
    for (const end of ends) end();
    expect(router.heldCount()).toEqual({ streams: 0, frames: 0, bytes: 0 });
    router.push(encodeFrame(BinaryKind.BlobChunk, 1, 0, bytes(8)));
    expect(router.heldCount().frames).toBe(1);
    router.close(1);
  });
});

describe("binaryRouterFor", () => {
  it("gives every connection its own router, so a replaced client still routes", () => {
    const first = fakeClient();
    const second = fakeClient();
    const seen: string[] = [];
    binaryRouterFor(first).listen(1, () => seen.push("first"));
    binaryRouterFor(second).listen(1, () => seen.push("second"));
    // Asking again binds nothing twice.
    binaryRouterFor(second);
    expect(second.listeners).toBe(1);

    second.send(encodeFrame(BinaryKind.BlobChunk, 1, 0, bytes(1)));
    first.send(encodeFrame(BinaryKind.BlobChunk, 1, 0, bytes(1)));
    expect(seen).toEqual(["second", "first"]);
  });
});
