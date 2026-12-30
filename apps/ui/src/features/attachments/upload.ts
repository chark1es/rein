import type { Attachment, BlobInfo, ClientRequest } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, clientSource, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { relayLink } from "@/lib/client/linkPace";
import { formatNumber, i18n } from "@/lib/i18n";
import { clientOwner } from "@/lib/keptHost";
import { holdBusy } from "@/lib/platform/otaSafeApply";

import { chunkBytes, MAX_ATTACHMENT_BYTES } from "./chunker";
import { BinaryKind, binaryRouterFor, encodeFrame } from "./frames";

export type UploadPhase =
  | "queued"
  | "hashing"
  | "uploading"
  | "committing"
  | "done"
  | "failed"
  | "cancelled";

/**
 * Why a file was not attached. A check the client makes keeps a kind and the
 * tray words it in the active language; a failed upload carries the text it
 * failed with (the daemon's own, or the client's, already translated).
 */
export type UploadFailure =
  | { kind: "empty" }
  | { kind: "tooLarge"; size: number; limit: number }
  | { kind: "nameTooLong" }
  | { kind: "error"; message: string; hint: string | null };

export type UploadSnapshot = {
  phase: UploadPhase;
  uploadId: string | null;
  streamId: number | null;
  chunkSize: number;
  nextSeq: number;
  sentBytes: number;
  totalBytes: number;
  digest: string | null;
  blob: BlobInfo | null;
  failure: UploadFailure | null;
};

export type UploadEvent =
  | { type: "hash_started" }
  | { type: "hashed"; digest: string }
  | {
      type: "begun";
      uploadId: string;
      streamId: number;
      chunkSize: number;
      sentBytes: number;
      nextSeq: number;
    }
  | { type: "chunk_acked"; sentBytes: number; nextSeq: number }
  | { type: "commit_started" }
  | { type: "committed"; blob: BlobInfo }
  | { type: "failed"; failure: UploadFailure }
  | { type: "cancelled" }
  | { type: "retrying" };

export function createUploadSnapshot(totalBytes: number): UploadSnapshot {
  return {
    phase: "queued",
    uploadId: null,
    streamId: null,
    chunkSize: 0,
    nextSeq: 0,
    sentBytes: 0,
    totalBytes,
    digest: null,
    blob: null,
    failure: null,
  };
}

/** Pure reducer so the upload lifecycle is testable without a socket. */
export function reduceUpload(state: UploadSnapshot, event: UploadEvent): UploadSnapshot {
  switch (event.type) {
    case "hash_started":
      return { ...state, phase: "hashing", failure: null };
    case "hashed":
      return { ...state, phase: "queued", digest: event.digest, failure: null };
    case "begun":
      return {
        ...state,
        phase: "uploading",
        uploadId: event.uploadId,
        streamId: event.streamId,
        chunkSize: event.chunkSize,
        sentBytes: event.sentBytes,
        nextSeq: event.nextSeq,
        failure: null,
      };
    case "chunk_acked":
      return { ...state, sentBytes: event.sentBytes, nextSeq: event.nextSeq };
    case "commit_started":
      return { ...state, phase: "committing" };
    case "committed":
      return { ...state, phase: "done", blob: event.blob, failure: null };
    case "failed":
      return { ...state, phase: "failed", failure: event.failure };
    case "cancelled":
      return { ...state, phase: "cancelled", failure: null };
    case "retrying":
      return { ...state, phase: "queued", failure: null };
  }
}

/** Converts a committed blob into the message attachment shape. */
export function toAttachment(blob: BlobInfo): Attachment {
  return {
    id: blob.id,
    name: blob.name,
    mime: blob.mime,
    size: blob.size,
    local_path: "",
  };
}

/** Reasons a file never reaches the daemon. */
export function validateFile(file: File): UploadFailure | null {
  if (file.size === 0) return { kind: "empty" };
  if (file.size > MAX_ATTACHMENT_BYTES) {
    return { kind: "tooLarge", size: file.size, limit: MAX_ATTACHMENT_BYTES };
  }
  if (file.name.length > 255) return { kind: "nameTooLong" };
  return null;
}

/** A failure as copy a person can act on, in the active language. */
export function describeUploadFailure(
  failure: UploadFailure,
  name: string,
): { message: string; hint: string | null } {
  switch (failure.kind) {
    case "empty":
      return {
        message: i18n.t("composer:attachments.errors.empty"),
        hint: i18n.t("composer:attachments.errors.emptyHint"),
      };
    case "tooLarge":
      return {
        message: i18n.t("composer:attachments.errors.tooLarge", {
          name,
          size: formatBytes(failure.size),
          limit: formatBytes(failure.limit),
        }),
        hint: i18n.t("composer:attachments.errors.tooLargeHint"),
      };
    case "nameTooLong":
      return {
        message: i18n.t("composer:attachments.errors.nameTooLong"),
        hint: i18n.t("composer:attachments.errors.nameTooLongHint", {
          max: formatNumber(255),
        }),
      };
    case "error":
      return { message: failure.message, hint: failure.hint };
  }
}

/** A size in binary units, with the number in the active language's format. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${formatNumber(bytes)} B`;
  const tenth = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
  if (bytes < 1024 * 1024) return `${formatNumber(bytes / 1024, tenth)} KiB`;
  return `${formatNumber(bytes / (1024 * 1024), tenth)} MiB`;
}

type Listener = () => void;

/**
 * How long to wait without upload progress. A connection that drops
 * is noticed by its status at once.
 */
const ACK_TIMEOUT_MS = 90_000;
/** Drops in a row, with no new byte accepted between them, before giving up. */
const MAX_DROPS = 3;

// Use the same small chunks on every path. A direct upload can switch to
// a slow relay without restarting or changing its sequence-to-byte mapping.
const CHUNK_BYTES = 32 * 1024;
const MAX_IN_FLIGHT = 16; // 512 KiB of payload across the entire client.

type ReleaseChunk = (deliveredBytes: number) => void;
type SendChunk = (release: ReleaseChunk) => void;

/** One turn per ready stream. ACK timers start only when a chunk gets its turn. */
export class UploadWindow {
  private readonly ready = new Map<SendChunk, number>();
  private scheduled = false;
  private active = 0;
  private limit = 1;
  private activeBytes = 0;
  private rate = 0;
  private base = Infinity;
  private generation = 0;
  private samplesLeft = 2;
  private path = "";
  private lastAck = -Infinity;

  /** A handoff may have to drain an entire direct flight on the relay. */
  get progressing(): boolean {
    return this.now() - this.lastAck < ACK_TIMEOUT_MS;
  }

  constructor(
    private readonly client: ReinClient,
    private readonly now = () => performance.now(),
  ) {}

  add(send: SendChunk, bytes: number): void {
    this.ready.set(send, bytes);
    this.schedule();
  }

  remove(send: SendChunk): void {
    this.ready.delete(send);
  }

  private reset(): void {
    this.limit = 1;
    this.generation += 1;
    this.base = Infinity;
    this.rate = 0;
    this.samplesLeft = 2;
  }

  private schedule(): void {
    if (this.scheduled || !this.ready.size) return;
    this.scheduled = true;
    // Finish all status listeners before dispatching another stream after
    // a disconnect. Rejoining the queue puts a stream at the back of the line.
    queueMicrotask(() => {
      const path = `${this.client.getSnapshot().transport}:${relayLink.network}`;
      if (path !== this.path || (!this.active && this.now() - this.lastAck > 30_000)) {
        this.path = path;
        this.reset();
      }
      while (this.active < this.limit && this.ready.size) {
        const [send, size] = this.ready.entries().next().value as [SendChunk, number];
        this.ready.delete(send);
        this.active += 1;
        this.activeBytes += size;
        const outstanding = this.activeBytes;
        const sent = this.now();
        const generation = this.generation;
        send((bytes) => {
          this.active -= 1;
          this.activeBytes -= size;
          if (bytes) this.lastAck = this.now();
          if (generation === this.generation) {
            if (!bytes) this.reset();
            else this.observe(bytes, outstanding, this.lastAck - sent);
          }
          this.schedule();
        });
      }
      this.scheduled = false;
    });
  }

  private observe(bytes: number, outstanding: number, elapsed: number): void {
    if (elapsed > 2_000) {
      this.reset();
      return;
    }
    if (bytes < CHUNK_BYTES / 2) return;
    // Subtract the small-packet RTT. Earlier chunks in this flight also
    // have to cross the uplink before this one can be acknowledged.
    const latency = this.client.getSnapshot().latencyMs;
    if (latency != null) this.base = Math.min(this.base, latency, elapsed);
    const base = Number.isFinite(this.base) ? this.base : 0;
    const expected = this.rate ? base + outstanding / this.rate : Infinity;
    const sample = outstanding / Math.max(1, elapsed - base);
    this.rate = this.rate ? (3 * this.rate + sample) / 4 : sample;
    if (elapsed > expected + Math.max(250, base / 2)) {
      // Ignore the rest of this flight when reducing the window.
      this.generation += 1;
      this.limit = Math.max(1, Math.floor(this.limit / 2));
      this.samplesLeft = this.limit;
    } else if (--this.samplesLeft <= 0) {
      const target = base ? 1 + Math.ceil((base * this.rate) / CHUNK_BYTES) : MAX_IN_FLIGHT;
      this.limit = Math.min(MAX_IN_FLIGHT, this.limit + Math.min(2, this.limit), target);
      this.samplesLeft = this.limit;
    }
  }
}

const uploadWindows = new WeakMap<ReinClient, UploadWindow>();

function uploadWindow(client: ReinClient): UploadWindow {
  let window = uploadWindows.get(client);
  if (!window) {
    window = new UploadWindow(client);
    uploadWindows.set(client, window);
  }
  return window;
}

/** Another computer answers where the one an upload is for did. */
class OtherComputer extends Error {}

/** Whether a connection is still with the computer it was with when this was first asked. */
function sameComputer(): (client: ReinClient) => boolean {
  let owner: string | null = null;
  return (client) => {
    const now = clientOwner(client);
    owner ??= now;
    return owner === now;
  };
}

/**
 * Drives one chunked upload: hash, stream chunks with per-frame acks, commit,
 * and resume from the daemon's byte count after a failure. An upload cut by a
 * dropped connection waits as `queued` and goes on by itself once the
 * connection is back. When another computer answers there, nothing goes to it: the
 * upload stays `queued`, `start` resolves with null, and it can be started again.
 */
export class AttachmentUploader {
  private snapshot: UploadSnapshot;
  private readonly listeners = new Set<Listener>();
  private bytes: Uint8Array | null = null;
  private promise: Promise<BlobInfo | null> | null = null;
  private cancelled = false;
  /** Cancels a transfer, including one queued behind another file. */
  private stopWaiting: (() => void) | null = null;
  /** Dropped connections since the daemon last accepted a chunk. */
  private drops = 0;
  /** It ended because another computer answered, and may be started again. */
  private isHeld = false;

  constructor(
    private client: ReinClient,
    /** The file that uploads: as picked, until `prepare` replaced it. */
    public file: File,
    /** Readies the file once, right before it is first read (`imageFit.ts`). */
    private prepare: (() => Promise<File>) | null = null,
    /**
     * Whether the file may go to the computer `client` is with. Asked right before
     * each request, as a connection can come back with another one (ADR-323).
     */
    private readonly mayGoTo: (client: ReinClient) => boolean = sameComputer(),
  ) {
    this.snapshot = createUploadSnapshot(file.size);
    // Listen from the start: an ack can overtake the reply naming its stream.
    binaryRouterFor(client);
  }

  /** Whether it stopped for another computer's sake. */
  get held(): boolean {
    return this.isHeld;
  }

  get name(): string {
    return this.file.name;
  }

  get mime(): string {
    return this.file.type || "application/octet-stream";
  }

  getSnapshot(): UploadSnapshot {
    return this.snapshot;
  }

  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Resolves with the committed blob, or null when cancelled/failed. */
  start(): Promise<BlobInfo | null> {
    if (this.promise) return this.promise;
    this.isHeld = false;
    const run = this.run();
    this.promise = run;
    void run.then(() => {
      if (this.isHeld && this.promise === run) this.promise = null;
    });
    return run;
  }

  /** Asks the file's own computer, and no other. */
  private ask<T extends ClientRequest>(body: T) {
    if (!this.mayGoTo(this.client)) throw new OtherComputer();
    return this.client.request(body);
  }

  /** Sends `AbortUpload` and stops reporting progress. */
  cancel(): void {
    if (this.snapshot.phase === "done" || this.snapshot.phase === "cancelled") return;
    this.cancelled = true;
    this.stopWaiting?.();
    if (this.snapshot.uploadId && this.mayGoTo(this.client)) {
      void this.client
        .request({ type: "abort_upload", upload_id: this.snapshot.uploadId })
        .catch(() => undefined);
    }
    this.transition({ type: "cancelled" });
  }

  /** Resume on the same computer, including after a renewed pairing. */
  retry(current?: (original: ReinClient) => ReinClient | null): Promise<BlobInfo | null> {
    if (this.snapshot.phase !== "failed") return this.start();
    const client = current?.(this.client);
    if (client && client !== this.client) {
      this.client = client;
      binaryRouterFor(client);
    }
    this.cancelled = false;
    this.drops = 0;
    this.promise = null;
    this.transition({ type: "retrying" });
    return this.start();
  }

  private transition(event: UploadEvent): void {
    this.snapshot = reduceUpload(this.snapshot, event);
    for (const listener of this.listeners) listener();
  }

  private async run(): Promise<BlobInfo | null> {
    // A reload (the phone switching to a downloaded interface) would lose it.
    const release = holdBusy();
    // An app put away goes on reconnecting to this computer until it is done.
    const done = this.client.needLink?.();
    try {
      for (;;) {
        try {
          return await this.attempt();
        } catch (error) {
          if (this.cancelled || this.snapshot.phase === "cancelled") {
            this.transition({ type: "cancelled" });
            return null;
          }
          if (error instanceof OtherComputer) {
            this.isHeld = true;
            this.transition({ type: "retrying" });
            return null;
          }
          if (this.lostConnection(error) && this.drops < MAX_DROPS) {
            this.drops += 1;
            this.transition({ type: "retrying" });
            if (await this.untilOnline()) continue;
            if (this.cancelled) return null;
          }
          const proto = toProtoError(error);
          this.transition({
            type: "failed",
            failure: { kind: "error", message: proto.message, hint: proto.hint },
          });
          return null;
        }
      }
    } finally {
      release();
      done?.();
    }
  }

  /** Whether `error` is the connection going away rather than a refusal. */
  private lostConnection(error: unknown): boolean {
    const kind = clientSource(toProtoError(error))?.kind;
    if (!kind || kind === "unexpected" || kind === "unreadable") return false;
    return kind === "notConnected" || this.client.getSnapshot().status !== "online";
  }

  /**
   * Waits for the connection to be online again. False when it will not come
   * back by itself (signed out, replaced) or the upload was cancelled.
   */
  private untilOnline(): Promise<boolean> {
    return new Promise((resolve) => {
      let off: () => void = () => undefined;
      const settle = (online: boolean) => {
        off();
        this.stopWaiting = null;
        resolve(online);
      };
      const check = () => {
        const { status, nextRetryAt } = this.client.getSnapshot();
        if (status === "online") settle(true);
        else if (status === "offline" && nextRetryAt == null) settle(false);
      };
      off = this.client.onStatus(check);
      this.stopWaiting = () => settle(false);
      check();
    });
  }

  /** One pass from wherever the upload stands to its commit. */
  private async attempt(): Promise<BlobInfo | null> {
    if (this.cancelled) {
      this.transition({ type: "cancelled" });
      return null;
    }

    if (!this.snapshot.digest) {
      if (!this.bytes) {
        this.transition({ type: "hash_started" });
        if (this.prepare) {
          this.file = await this.prepare();
          this.prepare = null;
          this.snapshot = { ...this.snapshot, totalBytes: this.file.size };
        }
        const buffer = await this.file.arrayBuffer();
        this.bytes = new Uint8Array(buffer);
      }
      if (this.cancelled) {
        this.transition({ type: "cancelled" });
        return null;
      }
      if (this.bytes.byteLength !== this.file.size) {
        throw new Error(i18n.t("composer:attachments.errors.changed"));
      }
      const { blake3Hex } = await import("./blake3");
      if (this.cancelled) {
        this.transition({ type: "cancelled" });
        return null;
      }
      this.transition({ type: "hashed", digest: blake3Hex(this.bytes) });
    }

    if (this.cancelled) {
      this.transition({ type: "cancelled" });
      return null;
    }

    if (!this.bytes) {
      throw new Error(i18n.t("composer:attachments.errors.released"));
    }
    const digest = this.snapshot.digest;
    if (!digest) throw new Error(i18n.t("composer:attachments.errors.hashMissing"));

    // Resume only when the daemon still knows this upload; a restart drops
    // the session and a fresh `BeginUpload` is the honest recovery.
    if (this.snapshot.uploadId && this.snapshot.chunkSize > 0) {
      try {
        const status = await this.ask({
          type: "query_upload",
          upload_id: this.snapshot.uploadId,
        });
        if (status.type === "upload_status") {
          const received = status.upload.received_bytes;
          const startSeq = Math.ceil(received / this.snapshot.chunkSize);
          if (!this.cancelled) {
            this.transition({
              type: "begun",
              uploadId: status.upload.upload_id,
              streamId: status.upload.stream_id,
              chunkSize: this.snapshot.chunkSize,
              sentBytes: received,
              nextSeq: startSeq,
            });
          }
        }
      } catch (error) {
        // Only an explicit refusal for a forgotten upload permits starting
        // over. A timeout leaves the same id available for another retry.
        if (error instanceof OtherComputer || toProtoError(error).code !== "not_found") throw error;
        this.snapshot = {
          ...createUploadSnapshot(this.file.size),
          digest: this.snapshot.digest,
        };
      }
    }

    if (!this.snapshot.uploadId) {
      if (this.cancelled) {
        this.transition({ type: "cancelled" });
        return null;
      }
      const started = await this.ask({
        type: "begin_upload",
        name: this.file.name || "attachment",
        size: this.file.size,
        mime_hint: this.mime,
      });
      if (started.type !== "upload_started") {
        throw new Error(i18n.t("composer:attachments.errors.noStream"));
      }
      if (this.cancelled) {
        void this.client
          .request({ type: "abort_upload", upload_id: started.upload.upload_id })
          .catch(() => undefined);
        this.transition({ type: "cancelled" });
        return null;
      }
      this.transition({
        type: "begun",
        uploadId: started.upload.upload_id,
        streamId: started.upload.stream_id,
        chunkSize: Math.min(CHUNK_BYTES, started.upload.chunk_size),
        sentBytes: 0,
        nextSeq: 0,
      });
    }

    const { uploadId, streamId, chunkSize } = this.snapshot;
    if (!uploadId || streamId === null || chunkSize <= 0) {
      throw new Error(i18n.t("composer:attachments.errors.incomplete"));
    }

    if (this.cancelled) return null;
    if (!this.mayGoTo(this.client)) throw new OtherComputer();
    await this.transfer(
      streamId,
      chunkBytes(this.bytes, chunkSize),
      this.snapshot.nextSeq,
      chunkSize,
    );
    if (this.cancelled) return null;

    this.transition({ type: "commit_started" });
    const committed = await this.ask({
      type: "commit_upload",
      upload_id: uploadId,
      blake3: digest,
    });
    if (committed.type !== "upload_committed") {
      throw new Error(i18n.t("composer:attachments.errors.notConfirmed"));
    }
    this.transition({ type: "committed", blob: committed.blob });
    return committed.blob;
  }

  private transfer(
    streamId: number,
    chunks: Uint8Array[],
    start: number,
    chunkSize: number,
  ): Promise<void> {
    if (start >= chunks.length) return Promise.resolve();
    const router = binaryRouterFor(this.client);
    const window = uploadWindow(this.client);
    return new Promise((resolve, reject) => {
      let next = start;
      let confirmed = start;
      let done = false;
      let paused = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const pending = new Map<number, ReleaseChunk>();
      const finish = (error?: unknown) => {
        if (done) return;
        done = true;
        window.remove(send);
        off();
        offStatus();
        offEnd?.();
        this.stopWaiting = null;
        clearTimeout(timer);
        for (const release of pending.values()) release(0);
        pending.clear();
        router.close(streamId);
        if (error !== undefined) reject(error);
        else resolve();
      };
      const stalled = () => {
        const percent = Math.min(0.99, this.snapshot.sentBytes / Math.max(1, this.file.size));
        finish(
          new Error(
            i18n.t("composer:attachments.errors.stalled", {
              name: this.file.name,
              percent: formatNumber(percent, { style: "percent" }),
            }),
          ),
        );
      };
      // Time the oldest unconfirmed chunk. A full direct flight can take
      // over 90 s to replay on a relay shared by several uploads.
      const arm = () => {
        clearTimeout(timer);
        if (paused || !pending.size) return;
        timer = setTimeout(() => {
          if (window.progressing) timer = setTimeout(stalled, ACK_TIMEOUT_MS);
          else stalled();
        }, ACK_TIMEOUT_MS);
      };
      const enqueue = () => {
        if (!done && !paused && next < chunks.length)
          window.add(send, chunks[next]?.byteLength ?? 0);
      };
      const send: SendChunk = (release) => {
        const seq = next++;
        const acknowledged = this.client.trackUploadChunk?.();
        pending.set(seq, (bytes) => {
          // Cancellation releases capacity without confirming delivery.
          if (bytes > 0) acknowledged?.();
          release(bytes);
        });
        if (pending.size === 1) arm();
        try {
          const payload = chunks[seq] as Uint8Array;
          this.client.sendBinary(encodeFrame(BinaryKind.BlobChunk, streamId, seq, payload));
          enqueue();
        } catch (error) {
          finish(error);
        }
      };
      const off = router.listen(streamId, (frame) => {
        if (frame.kind !== BinaryKind.Ack) return;
        const release = pending.get(frame.seq);
        if (!release) return;
        pending.delete(frame.seq);
        release(chunks[frame.seq]?.byteLength ?? 0);
        // Only report the contiguous prefix, even if ACKs arrive out of order.
        if (frame.seq !== confirmed) return;
        while (confirmed < next && !pending.has(confirmed)) confirmed += 1;
        this.drops = 0;
        const sentBytes = Math.min(this.file.size, confirmed * chunkSize);
        this.transition({ type: "chunk_acked", sentBytes, nextSeq: confirmed });
        if (confirmed === chunks.length) finish();
        else arm();
      });
      const disconnected = () =>
        finish(new ReinRequestError(clientProto("internal", "notConnected")));
      const offEnd = this.client.onSessionEnd?.(disconnected);
      const onStatus = ({ status }: ReturnType<ReinClient["getSnapshot"]>) => {
        if (done) return;
        // The engine retains these records and replays them on a new path.
        // Keep listening on the same stream until the session actually ends.
        if (status !== "online" && (status !== "degraded" || !offEnd)) {
          disconnected();
          return;
        }
        const degraded = status === "degraded";
        if (paused === degraded) return;
        paused = degraded;
        arm();
        if (paused) window.remove(send);
        else enqueue();
      };
      const offStatus = this.client.onStatus(onStatus);
      this.stopWaiting = () => finish();
      onStatus(this.client.getSnapshot());
      enqueue();
    });
  }
}
