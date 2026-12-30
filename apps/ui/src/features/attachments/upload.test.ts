import { afterEach, describe, expect, it, vi } from "vitest";

import type { BlobInfo } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { setKeptHosts } from "@/lib/keptHost";
import { MAX_ATTACHMENT_BYTES } from "./chunker";
import { decodeFrame } from "./frames";
import {
  AttachmentUploader,
  createUploadSnapshot,
  describeUploadFailure,
  formatBytes,
  reduceUpload,
  toAttachment,
  type UploadSnapshot,
  UploadWindow,
  validateFile,
} from "./upload";

await ensureNamespaces(["composer"]);

function blob(overrides: Partial<BlobInfo> = {}): BlobInfo {
  return {
    id: "00ff",
    name: "diagram.png",
    mime: "image/png",
    size: 2048,
    created_at: "2026-11-12T00:00:00Z",
    has_thumbnail: false,
    ...overrides,
  };
}

function snapshot(overrides: Partial<UploadSnapshot> = {}): UploadSnapshot {
  return { ...createUploadSnapshot(2048), ...overrides };
}

describe("upload state machine", () => {
  it("moves from hashing to uploading to done", () => {
    let state = createUploadSnapshot(2048);
    expect(state.phase).toBe("queued");

    state = reduceUpload(state, { type: "hash_started" });
    expect(state.phase).toBe("hashing");

    state = reduceUpload(state, { type: "hashed", digest: "abc123" });
    expect(state).toMatchObject({ phase: "queued", digest: "abc123", failure: null });

    state = reduceUpload(state, {
      type: "begun",
      uploadId: "up_1",
      streamId: 72,
      chunkSize: 1024,
      sentBytes: 0,
      nextSeq: 0,
    });
    expect(state).toMatchObject({
      phase: "uploading",
      uploadId: "up_1",
      streamId: 72,
      chunkSize: 1024,
    });

    state = reduceUpload(state, { type: "chunk_acked", sentBytes: 1024, nextSeq: 1 });
    expect(state).toMatchObject({ sentBytes: 1024, nextSeq: 1, phase: "uploading" });

    state = reduceUpload(state, { type: "commit_started" });
    expect(state.phase).toBe("committing");

    const committed = blob();
    state = reduceUpload(state, { type: "committed", blob: committed });
    expect(state).toMatchObject({ phase: "done", blob: committed, failure: null });
  });

  it("keeps progress when a chunk fails so retry can resume", () => {
    const failed = reduceUpload(
      snapshot({
        phase: "uploading",
        uploadId: "up_1",
        streamId: 72,
        chunkSize: 1024,
        sentBytes: 1024,
        nextSeq: 1,
        digest: "abc123",
      }),
      {
        type: "failed",
        failure: { kind: "error", message: "Connection dropped.", hint: "Retry." },
      },
    );

    expect(failed.phase).toBe("failed");
    expect(failed.failure).toEqual({
      kind: "error",
      message: "Connection dropped.",
      hint: "Retry.",
    });
    expect(failed).toMatchObject({
      uploadId: "up_1",
      chunkSize: 1024,
      sentBytes: 1024,
      nextSeq: 1,
      digest: "abc123",
    });

    const retried = reduceUpload(failed, { type: "retrying" });
    expect(retried).toMatchObject({ phase: "queued", failure: null, uploadId: "up_1" });
    expect(retried.sentBytes).toBe(1024);
  });

  it("resets to the daemon's resume point on a new begun event", () => {
    const state = reduceUpload(
      snapshot({ phase: "failed", uploadId: "up_1", streamId: 72, chunkSize: 1024 }),
      {
        type: "begun",
        uploadId: "up_1",
        streamId: 72,
        chunkSize: 1024,
        sentBytes: 2048,
        nextSeq: 2,
      },
    );

    expect(state).toMatchObject({
      phase: "uploading",
      sentBytes: 2048,
      nextSeq: 2,
      failure: null,
    });
  });

  it("clears the failure when cancelled", () => {
    const state = reduceUpload(
      snapshot({ phase: "failed", failure: { kind: "error", message: "No.", hint: null } }),
      { type: "cancelled" },
    );
    expect(state).toMatchObject({ phase: "cancelled", failure: null });
  });
});

describe("validateFile", () => {
  it("accepts a normal file", () => {
    expect(validateFile(new File(["hello"], "notes.txt", { type: "text/plain" }))).toBeNull();
  });

  it("rejects an empty file with an action", () => {
    const failure = validateFile(new File([], "empty.txt"));
    expect(failure).toEqual({ kind: "empty" });
    const text = describeUploadFailure(failure as NonNullable<typeof failure>, "empty.txt");
    expect(text.message).toMatch(/empty/i);
    expect(text.hint).toMatch(/remove/i);
  });

  it("rejects a file over the daemon limit and names both sizes", () => {
    const failure = validateFile(new File([new Uint8Array(MAX_ATTACHMENT_BYTES + 1)], "huge.bin"));
    expect(failure).toMatchObject({ kind: "tooLarge" });
    const text = describeUploadFailure(failure as NonNullable<typeof failure>, "huge.bin");
    expect(text.message).toContain("huge.bin");
    expect(text.message).toContain("50.0 MiB");
    expect(text.hint).toMatch(/compress|split/i);
  });

  it("rejects a filename longer than 255 characters", () => {
    const failure = validateFile(new File(["x"], `${"a".repeat(256)}.txt`));
    expect(failure).toEqual({ kind: "nameTooLong" });
    const text = describeUploadFailure(failure as NonNullable<typeof failure>, "a.txt");
    expect(text.message).toMatch(/name is too long/i);
    expect(text.hint).toContain("255");
  });

  it("words a check in the language active when it is shown", async () => {
    const failure = validateFile(new File([new Uint8Array(MAX_ATTACHMENT_BYTES + 1)], "huge.bin"));
    await setLocalePreference("es");
    const text = describeUploadFailure(failure as NonNullable<typeof failure>, "huge.bin");
    expect(text.message).toBe("huge.bin ocupa 50,0 MiB; el límite es 50,0 MiB.");
    // A daemon's own text is shown as sent.
    expect(
      describeUploadFailure({ kind: "error", message: "Disk full.", hint: null }, "x").message,
    ).toBe("Disk full.");
  });
});

describe("toAttachment", () => {
  it("drops daemon-only blob fields and sets an empty local path", () => {
    expect(toAttachment(blob())).toEqual({
      id: "00ff",
      name: "diagram.png",
      mime: "image/png",
      size: 2048,
      local_path: "",
    });
  });
});

describe("formatBytes", () => {
  it("uses bytes, KiB and MiB at their boundaries", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1023)).toBe("1,023 B");
    expect(formatBytes(1024)).toBe("1.0 KiB");
    expect(formatBytes(1024 * 1024)).toBe("1.0 MiB");
  });
  it("never calls begin_upload when cancelled while the lazy blake3 hasher import is pending", async () => {
    vi.resetModules();
    let releaseHasher!: (mod: { blake3Hex: (bytes: Uint8Array) => string }) => void;
    vi.doMock(
      "./blake3",
      () =>
        new Promise<{ blake3Hex: (bytes: Uint8Array) => string }>((resolve) => {
          releaseHasher = resolve;
        }),
    );
    try {
      const { AttachmentUploader: FreshUploader } = await import("./upload");
      const request = vi.fn(async () => ({
        type: "upload_started" as const,
        upload: { upload_id: "u1", stream_id: 1, chunk_size: 4096 },
      }));
      const fakeClient = {
        request,
        sendBinary: vi.fn(),
        onBinary: () => () => undefined,
      } as unknown as ConstructorParameters<typeof AttachmentUploader>[0];

      const uploader = new FreshUploader(fakeClient, new File(["hello"], "note.txt"));
      const runPromise = uploader.start();

      // Wait until file bytes are read and the lazy `./blake3` import is pending.
      await vi.waitFor(() => expect(releaseHasher).toBeTypeOf("function"));

      uploader.cancel();
      expect(uploader.getSnapshot().phase).toBe("cancelled");

      // Resolving the deferred hasher after cancellation must not start an upload.
      releaseHasher({ blake3Hex: () => "ab".repeat(32) });
      const result = await runPromise;
      expect(result).toBeNull();
      expect(uploader.getSnapshot().phase).toBe("cancelled");
      expect(request).not.toHaveBeenCalled();
    } finally {
      vi.doUnmock("./blake3");
      vi.resetModules();
    }
  });
});

describe("an upload holds off an automatic interface switch (WP39)", () => {
  /** A daemon that acks every chunk at once, then answers commit with `commit`. */
  function fakeDaemon(commit: () => Promise<unknown>) {
    const listeners = new Set<(data: ArrayBuffer) => void>();
    let releaseBegin!: () => void;
    const begun = new Promise<void>((resolve) => {
      releaseBegin = resolve;
    });
    const client = {
      getSnapshot: () => ({ status: "online" }),
      onStatus: () => () => undefined,
      onBinary: (listener: (data: ArrayBuffer) => void) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      sendBinary: (frame: Uint8Array) => {
        // An ack is the chunk's header with the Ack kind (5) and no payload.
        const ack = new Uint8Array(16);
        ack.set(frame.subarray(0, 16));
        ack[3] = 5;
        queueMicrotask(() => {
          for (const listener of listeners) listener(ack.buffer);
        });
      },
      request: vi.fn(async (request: { type: string }) => {
        if (request.type === "begin_upload") {
          await begun;
          return {
            type: "upload_started",
            upload: { upload_id: "up_1", stream_id: 7, chunk_size: 65_536 },
          };
        }
        if (request.type === "commit_upload") return commit();
        throw new Error(`unexpected ${request.type}`);
      }),
    } as unknown as ConstructorParameters<typeof AttachmentUploader>[0];
    return { client, releaseBegin };
  }

  async function freshModules() {
    vi.resetModules();
    const { AttachmentUploader: Uploader } = await import("./upload");
    const safeApply = await import("@/lib/platform/otaSafeApply");
    return { Uploader, isBusy: safeApply.isBusy };
  }

  it("asks for its computer's connection while it runs, and only then (ADR-297)", async () => {
    const { Uploader } = await freshModules();
    const { client, releaseBegin } = fakeDaemon(async () => ({
      type: "upload_committed",
      blob: blob({ name: "note.txt", size: 5 }),
    }));
    let users = 0;
    Object.assign(client, {
      needLink: () => {
        users += 1;
        return () => {
          users -= 1;
        };
      },
    });
    const run = new Uploader(client, new File(["hello"], "note.txt")).start();
    await vi.waitFor(() => expect(client.request).toHaveBeenCalled());
    expect(users).toBe(1);
    releaseBegin();
    await run;
    expect(users).toBe(0);
  });

  it("is busy while it runs and lets go once it commits", async () => {
    const { Uploader, isBusy } = await freshModules();
    const { client, releaseBegin } = fakeDaemon(async () => ({
      type: "upload_committed",
      blob: blob({ name: "note.txt", size: 5 }),
    }));
    const uploader = new Uploader(client, new File(["hello"], "note.txt"));
    expect(isBusy()).toBe(false);
    const run = uploader.start();
    await vi.waitFor(() => expect(client.request).toHaveBeenCalled());
    expect(isBusy()).toBe(true);
    releaseBegin();
    expect((await run)?.name).toBe("note.txt");
    expect(isBusy()).toBe(false);
  });

  it("lets go when it fails too", async () => {
    const { Uploader, isBusy } = await freshModules();
    const { client, releaseBegin } = fakeDaemon(async () => {
      throw new Error("disk full");
    });
    const uploader = new Uploader(client, new File(["hello"], "note.txt"));
    const run = uploader.start();
    await vi.waitFor(() => expect(client.request).toHaveBeenCalled());
    expect(isBusy()).toBe(true);
    releaseBegin();
    expect(await run).toBeNull();
    expect(uploader.getSnapshot().phase).toBe("failed");
    expect(isBusy()).toBe(false);
  });
});

describe("an upload cut by a dropped connection", () => {
  const CHUNK = 4;

  /**
   * A daemon that keeps what it was sent, behind a connection the test drops
   * and brings back. `dropAt` cuts it as that chunk goes out, once.
   */
  function flakyDaemon(dropAt: number[], maximum = CHUNK, latencyMs = 40, hold = false) {
    const acknowledged = vi.fn();
    const ended = new Set<() => void>();
    const held: Array<() => void> = [];
    const binary = new Set<(data: ArrayBuffer) => void>();
    const statuses = new Set<(snapshot: { status: string }) => void>();
    const drops = [...dropAt];
    const chunks: number[] = [];
    let inFlight = 0;
    let peak = 0;
    const requests: string[] = [];
    let received = 0;
    let snapshot = { status: "online", nextRetryAt: null as number | null };
    const go = (status: string, nextRetryAt: number | null = null) => {
      snapshot = { status, nextRetryAt };
      for (const listener of [...statuses]) listener(snapshot);
    };
    const client = {
      getSnapshot: () => ({ ...snapshot, transport: "relay", latencyMs }),
      trackUploadChunk: () => acknowledged,
      onSessionEnd: (listener: () => void) => {
        ended.add(listener);
        return () => ended.delete(listener);
      },
      onStatus: (listener: (snapshot: { status: string }) => void) => {
        statuses.add(listener);
        return () => statuses.delete(listener);
      },
      onBinary: (listener: (data: ArrayBuffer) => void) => {
        binary.add(listener);
        return () => binary.delete(listener);
      },
      sendBinary: (frame: Uint8Array) => {
        const seq = decodeFrame(frame)?.seq ?? -1;
        if (drops[0] === seq) {
          drops.shift();
          queueMicrotask(() => {
            go("degraded", Date.now() + 1_000);
            for (const listener of [...ended]) listener();
          });
          return;
        }
        chunks.push(seq);
        peak = Math.max(peak, ++inFlight);
        received += frame.length - 16;
        const ack = new Uint8Array(16);
        ack.set(frame.subarray(0, 16));
        ack[3] = 5;
        const deliver = () => {
          inFlight -= 1;
          for (const listener of [...binary]) listener(ack.buffer);
        };
        if (hold) held.push(deliver);
        else queueMicrotask(deliver);
      },
      request: async (request: { type: string }) => {
        requests.push(request.type);
        const upload = { upload_id: "up_1", stream_id: 7, chunk_size: maximum };
        if (request.type === "begin_upload") return { type: "upload_started", upload };
        if (request.type === "query_upload") {
          return { type: "upload_status", upload: { ...upload, received_bytes: received } };
        }
        if (request.type === "commit_upload") {
          return { type: "upload_committed", blob: blob({ size: received }) };
        }
        return { type: "ack" };
      },
    } as unknown as ConstructorParameters<typeof AttachmentUploader>[0];
    return { client, chunks, requests, go, held, acknowledged, peak: () => peak };
  }

  const file = () => new File(["abcdefghijkl"], "photo.jpg");

  it("does not go on with another computer that answers at the same address", async () => {
    const { client, chunks, requests, go } = flakyDaemon([1]);
    /** Who answers there. */
    let owner = "journal:a";
    setKeptHosts({
      ofThread: () => null,
      ofComputer: () => owner,
      ofClient: () => owner,
      front: () => "local",
      countOf: () => 0,
      hasThread: () => false,
      mayTake: () => true,
      remember: () => undefined,
    });
    try {
      const uploader = new AttachmentUploader(client, file());
      const run = uploader.start();
      await vi.waitFor(() => expect(client.getSnapshot().status).toBe("degraded"));
      owner = "journal:b";
      go("online");
      expect(await run).toBeNull();
      expect(requests).toEqual(["begin_upload"]);
      expect(chunks).toEqual([0]);
      expect(uploader.getSnapshot()).toMatchObject({ phase: "queued", failure: null });
      // Nor is it told to forget an upload it never had, and a new try changes nothing.
      expect(await uploader.start()).toBeNull();
      expect(requests).toEqual(["begin_upload"]);
      // The first one is back.
      owner = "journal:a";
      expect(await uploader.start()).not.toBeNull();
      expect(requests).toEqual(["begin_upload", "query_upload", "commit_upload"]);
    } finally {
      setKeptHosts(null);
    }
  });

  it.each([
    { rate: 125, rtt: 50, minimum: 0.85 }, // 1 Mbit/s
    { rate: 625, rtt: 600, minimum: 0.7 }, // 5 Mbit/s
    { rate: 8, rtt: 1_500, minimum: 0.7 }, // 64 kbit/s
  ])(
    "accounts for serialized writes at $rate bytes/ms and $rtt ms RTT",
    async ({ rate, rtt, minimum }) => {
      let now = 0;
      let wire = 0;
      let sent = 0;
      let peak = 0;
      const size = 32 * 1024;
      const count = 160;
      const acks: { at: number; release: (bytes: number) => void }[] = [];
      const window = new UploadWindow(flakyDaemon([], size, rtt).client, () => now);
      const send = (release: (bytes: number) => void) => {
        wire = Math.max(wire, now) + size / rate;
        acks.push({ at: wire + rtt, release });
        peak = Math.max(peak, acks.length);
        if (++sent < count) window.add(send, size);
      };
      window.add(send, size);
      for (let i = 0; i < count; i++) {
        await Promise.resolve();
        const ack = acks.shift();
        if (!ack) throw new Error("upload stopped");
        now = ack.at;
        ack.release(size);
      }
      expect((count * size) / (now * rate)).toBeGreaterThan(minimum);
      expect(peak).toBeLessThanOrEqual(rate === 8 ? 1 : 16);
    },
  );

  it("shares one upload window and leaves control requests ahead of queued files", async () => {
    let listener: (data: ArrayBuffer) => void = () => undefined;
    const inFlight: Uint8Array[] = [];
    const sent: string[] = [];
    let streams = 0;
    let transport = "direct";
    const client = {
      getSnapshot: () => ({ status: "online", transport }),
      onStatus: () => () => undefined,
      onBinary: (receive: typeof listener) => {
        listener = receive;
        return () => undefined;
      },
      sendBinary: (frame: Uint8Array) => {
        inFlight.push(frame);
        sent.push("chunk");
      },
      request: async (request: { type: string }) => {
        if (request.type === "begin_upload") {
          const id = ++streams;
          return {
            type: "upload_started",
            upload: { upload_id: String(id), stream_id: id, chunk_size: 1024 * 1024 },
          };
        }
        if (request.type === "commit_upload") return { type: "upload_committed", blob: blob() };
        sent.push(request.type);
        return { type: "ack" };
      },
    } as unknown as ConstructorParameters<typeof AttachmentUploader>[0];
    const uploads = Array.from(
      { length: 10 },
      (_, index) =>
        new AttachmentUploader(client, new File([new Uint8Array(8 * 32768)], String(index))),
    );
    const results = uploads.map((upload) => upload.start());
    await vi.waitFor(() => expect(streams).toBe(10));
    await vi.waitFor(() => expect(inFlight).toHaveLength(1));
    transport = "relay";
    await client.request({ type: "list_hosts" });
    expect(sent).toEqual(["chunk", "list_hosts"]);
    const first = decodeFrame(inFlight[0] as Uint8Array)?.streamId;
    const queued = uploads.find((upload) => upload.getSnapshot().streamId !== first);
    queued?.cancel();
    let peak = 0;
    for (let delivered = 0; delivered < 9 * 8; ) {
      await Promise.resolve();
      expect(inFlight.length).toBeGreaterThan(0);
      peak = Math.max(peak, inFlight.length);
      expect(inFlight.length).toBeLessThanOrEqual(16);
      for (const frame of inFlight.splice(0)) {
        const chunk = decodeFrame(frame);
        expect(chunk?.payload.byteLength).toBe(32768);
        expect(chunk?.streamId).not.toBe(queued?.getSnapshot().streamId);
        const ack = new Uint8Array(16);
        ack.set(frame.subarray(0, 16));
        ack[3] = 5;
        listener(ack.buffer);
        delivered += 1;
      }
    }
    expect(peak).toBeGreaterThan(1);
    expect((await Promise.all(results)).filter(Boolean)).toHaveLength(9);
  });

  it("keeps a full upload flight across degradation and slow relay replay", async () => {
    vi.useFakeTimers();
    try {
      const size = 32 * 1024;
      const daemon = flakyDaemon([], size, 0, true);
      const read = daemon.client.getSnapshot;
      let direct = true;
      vi.spyOn(daemon.client, "getSnapshot").mockImplementation(() => ({
        ...read(),
        transport: direct ? "direct" : "relay",
      }));
      const bytes = new Uint8Array(80 * size);
      const uploader = new AttachmentUploader(daemon.client, new File([bytes], "photo.jpg"));
      const run = uploader.start();
      await vi.waitFor(() => expect(daemon.held).toHaveLength(1));
      for (let i = 0; i < 80 && daemon.held.length < 16; i++) {
        daemon.held.shift()?.();
        await Promise.resolve();
      }
      expect(daemon.held).toHaveLength(16);
      const sent = daemon.chunks.length;
      daemon.go("degraded");
      await vi.advanceTimersByTimeAsync(190_000);
      expect(daemon.chunks).toHaveLength(sent);
      expect(daemon.acknowledged).toHaveBeenCalledTimes(sent - 16);
      expect(uploader.getSnapshot().phase).toBe("uploading");
      direct = false;
      daemon.go("online");
      for (let i = 0; i < 80 - sent + 16; i++) {
        await vi.advanceTimersByTimeAsync(6_000);
        expect(daemon.held.length).toBeGreaterThan(0);
        daemon.held.shift()?.();
      }
      expect(await run).toMatchObject({ size: bytes.length });
      expect(daemon.requests).toEqual(["begin_upload", "commit_upload"]);
      expect(daemon.chunks).toEqual(Array.from({ length: 80 }, (_, i) => i));
      expect(daemon.acknowledged).toHaveBeenCalledTimes(80);
    } finally {
      vi.useRealTimers();
    }
  });

  it("retains the upload id when a recovery query times out", async () => {
    const daemon = flakyDaemon([1]);
    const uploader = new AttachmentUploader(daemon.client, file());
    const run = uploader.start();
    await vi.waitFor(() => expect(daemon.client.getSnapshot().status).toBe("degraded"));
    vi.spyOn(daemon.client, "request").mockRejectedValueOnce(
      new ReinRequestError({ code: "internal", message: "timeout", hint: null }),
    );
    daemon.go("online");
    expect(await run).toBeNull();
    expect(uploader.getSnapshot().uploadId).toBe("up_1");
    expect(await uploader.retry()).toMatchObject({ size: 12 });
    expect(daemon.requests).toEqual(["begin_upload", "query_upload", "commit_upload"]);
  });

  it("pipelines prompt chunks within a byte budget and resumes a dropped flight", async () => {
    const daemon = flakyDaemon([3], 1024 * 1024, 700);
    const bytes = new Uint8Array(40 * 32768 + 100);
    const uploader = new AttachmentUploader(daemon.client, new File([bytes], "photo.jpg"));
    const run = uploader.start();
    await vi.waitFor(() => expect(daemon.client.getSnapshot().status).toBe("degraded"));
    await vi.waitFor(() => expect(uploader.getSnapshot().phase).toBe("queued"));
    daemon.go("online");
    expect(await run).toMatchObject({ size: bytes.length });
    expect(daemon.chunks).toEqual(Array.from({ length: 41 }, (_, index) => index));
    expect(daemon.peak()).toBeGreaterThan(1);
    expect(daemon.peak() * 32768).toBeLessThanOrEqual(512 * 1024);
  });

  it("uses short relay chunks and resumes with the original size on a faster link", async () => {
    const daemon = flakyDaemon([1], 1024 * 1024, 900);
    const bytes = new Uint8Array(80 * 1024);
    const uploader = new AttachmentUploader(daemon.client, new File([bytes], "photo.jpg"));
    const run = uploader.start();
    await vi.waitFor(() => expect(uploader.getSnapshot().phase).toBe("queued"));
    expect(uploader.getSnapshot()).toMatchObject({ chunkSize: 32768, sentBytes: 32768 });
    const read = daemon.client.getSnapshot;
    vi.spyOn(daemon.client, "getSnapshot").mockImplementation(() => ({ ...read(), latencyMs: 40 }));
    daemon.go("online");
    expect(await run).toMatchObject({ size: bytes.length });
    expect(daemon.chunks).toEqual([0, 1, 2]);
  });

  it("goes on from the daemon's byte count once the connection is back, with no Retry", async () => {
    const daemon = flakyDaemon([1]);
    const uploader = new AttachmentUploader(daemon.client, file());
    const phases: string[] = [];
    uploader.subscribe(() => phases.push(uploader.getSnapshot().phase));
    const run = uploader.start();
    await vi.waitFor(() => expect(phases.at(-1)).toBe("queued"));
    // At once, not when an ack times out; and what was sent stays sent.
    expect(uploader.getSnapshot()).toMatchObject({ uploadId: "up_1", sentBytes: 4 });
    expect(daemon.requests).toEqual(["begin_upload"]);

    daemon.go("online");
    expect((await run)?.size).toBe(12);
    expect(daemon.requests).toEqual(["begin_upload", "query_upload", "commit_upload"]);
    expect(daemon.chunks).toEqual([0, 1, 2]);
    expect(phases).not.toContain("failed");
  });

  it("fails after dropping again and again without a byte getting through", async () => {
    const daemon = flakyDaemon([0, 0, 0, 0]);
    const uploader = new AttachmentUploader(daemon.client, file());
    const run = uploader.start();
    for (let drop = 0; drop < 3; drop += 1) {
      await vi.waitFor(() => expect(daemon.client.getSnapshot().status).toBe("degraded"));
      await vi.waitFor(() => expect(uploader.getSnapshot().phase).toBe("queued"));
      daemon.go("online");
    }
    expect(await run).toBeNull();
    expect(uploader.getSnapshot().phase).toBe("failed");
  });

  it("fails when the connection will not come back by itself", async () => {
    const daemon = flakyDaemon([1]);
    const uploader = new AttachmentUploader(daemon.client, file());
    const run = uploader.start();
    await vi.waitFor(() => expect(uploader.getSnapshot().phase).toBe("queued"));
    await vi.waitFor(() => expect(uploader.getSnapshot().uploadId).toBe("up_1"));
    await vi.waitFor(() => expect(daemon.client.getSnapshot().status).toBe("degraded"));
    daemon.go("offline");
    expect(await run).toBeNull();
    expect(uploader.getSnapshot().phase).toBe("failed");
  });

  it("uses the replacement connection for both requests and acknowledgements on Retry", async () => {
    const original = flakyDaemon([1]);
    const renewed = flakyDaemon([]);
    const uploader = new AttachmentUploader(original.client, file());
    const run = uploader.start();
    await vi.waitFor(() => expect(original.client.getSnapshot().status).toBe("degraded"));
    original.go("offline");
    expect(await run).toBeNull();
    const result = await uploader.retry((previous) => {
      expect(previous).toBe(original.client);
      return renewed.client;
    });
    expect(result?.size).toBe(12);
    expect(original.requests).toEqual(["begin_upload"]);
    expect(renewed.requests).toEqual(["query_upload", "commit_upload"]);
  });

  it("stops waiting for the connection when it is removed", async () => {
    const daemon = flakyDaemon([1]);
    const uploader = new AttachmentUploader(daemon.client, file());
    const run = uploader.start();
    await vi.waitFor(() => expect(daemon.client.getSnapshot().status).toBe("degraded"));
    await vi.waitFor(() => expect(uploader.getSnapshot().phase).toBe("queued"));
    uploader.cancel();
    expect(await run).toBeNull();
    expect(uploader.getSnapshot().phase).toBe("cancelled");
  });
});

afterEach(async () => {
  await setLocalePreference("en");
});
