/**
 * Binary frame codec for attachment uploads and downloads (ADR-007/008).
 *
 * Every binary WebSocket message starts with the protocol's fixed 16-byte
 * little-endian header. Keeping the codec here means `ReinClient` only moves
 * bytes and the attachments feature owns the meaning of a stream.
 */

export const BINARY_HEADER_LEN = 16;
export const BINARY_MAGIC = [0x48, 0x34] as const; // "H4"

/** Binary kind discriminants from `rein-protocol::binary`. */
export const BinaryKind = {
  PtyOutput: 1,
  PtySnapshot: 2,
  PtyInput: 3,
  BlobChunk: 4,
  Ack: 5,
  Resize: 6,
} as const;

export type DecodedFrame = {
  kind: number;
  streamId: number;
  seq: number;
  payload: Uint8Array;
};

/** Encodes one frame. `payload` is copied into the returned buffer. */
export function encodeFrame(
  kind: number,
  streamId: number,
  seq: number,
  payload: Uint8Array = new Uint8Array(0),
): Uint8Array {
  const bytes = new Uint8Array(BINARY_HEADER_LEN + payload.length);
  bytes[0] = BINARY_MAGIC[0];
  bytes[1] = BINARY_MAGIC[1];
  bytes[2] = 1; // framing version
  bytes[3] = kind;
  const view = new DataView(bytes.buffer);
  view.setUint32(4, streamId, true);
  view.setBigUint64(8, BigInt(seq), true);
  bytes.set(payload, BINARY_HEADER_LEN);
  return bytes;
}

/** Decodes one WebSocket binary message, or returns null if it is not ours. */
export function decodeFrame(data: ArrayBuffer | Uint8Array): DecodedFrame | null {
  const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
  if (bytes.length < BINARY_HEADER_LEN) return null;
  if (bytes[0] !== BINARY_MAGIC[0] || bytes[1] !== BINARY_MAGIC[1]) return null;
  if (bytes[2] !== 1) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return {
    kind: bytes[3] ?? 0,
    streamId: view.getUint32(4, true),
    seq: Number(view.getBigUint64(8, true)),
    payload: bytes.subarray(BINARY_HEADER_LEN),
  };
}

type FrameListener = (frame: DecodedFrame) => void;

/** What a router listens on: one connection's binary messages. */
export type BinarySource = {
  onBinary: (listener: (data: ArrayBuffer) => void) => () => void;
  /** The daemon connection the streams were numbered on ended. */
  onSessionEnd?: (listener: () => void) => () => void;
};

/**
 * Bounds on frames held for a stream nobody listens to yet. A blob chunk or
 * ack overtakes the reply that names its stream by a tick at most, so a few
 * seconds and a few megabytes are plenty; anything older or past the cap
 * is a stream nobody is going to claim.
 */
export const FRAME_BUFFER_LIMITS = {
  /** Frames held for one stream before the oldest are dropped. */
  perStream: 1024,
  /** Frames held across every stream of one connection. */
  totalFrames: 2048,
  /** Payload bytes held across every stream of one connection. */
  totalBytes: 32 * 1024 * 1024,
  /** How long an unclaimed frame is kept. */
  ttlMs: 10_000,
} as const;

/** Finished downloads remembered so their late chunks are not held. */
const MAX_CLOSED = 256;

/** Only the frames an attachment stream can claim are ever held. */
const CLAIMABLE_KINDS: ReadonlySet<number> = new Set([BinaryKind.BlobChunk, BinaryKind.Ack]);

type HeldFrame = { frame: DecodedFrame; at: number };

/**
 * Routes one connection's decoded binary frames to the feature that opened a
 * stream.
 *
 * Binary replies can arrive before the `await` that learns the stream id
 * finishes, so blob chunks and acks for a stream with no listener are held
 * and drained by the first `listen`. Terminal output shares the socket but
 * is the terminal controller's, so it is never held here. What is held is
 * bounded per stream, per connection and in time, and a stream's leftovers
 * are dropped as soon as its transfer ends ({@link BinaryRouter.close}).
 */
export class BinaryRouter {
  private readonly listeners = new Map<number, Set<FrameListener>>();
  private readonly buffered = new Map<number, HeldFrame[]>();
  /** Streams whose transfer ended, oldest first. */
  private readonly closed = new Set<number>();
  private heldFrames = 0;
  private heldBytes = 0;
  /** When the last blob chunk of any stream came. */
  private lastChunkAt = Number.NEGATIVE_INFINITY;
  private sweepTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(
    private readonly now: () => number = Date.now,
    private readonly limits: {
      readonly [K in keyof typeof FRAME_BUFFER_LIMITS]: number;
    } = FRAME_BUFFER_LIMITS,
  ) {}

  push(data: ArrayBuffer | Uint8Array): void {
    const frame = decodeFrame(data);
    if (!frame) return;
    if (frame.kind === BinaryKind.BlobChunk) this.lastChunkAt = this.now();
    const listeners = this.listeners.get(frame.streamId);
    if (listeners && listeners.size > 0) {
      this.dispatch(frame, listeners);
      return;
    }
    if (!CLAIMABLE_KINDS.has(frame.kind)) return;
    // The rest of a download nobody wants any more. An upload's acks are not
    // skipped: it goes on with the same stream after a retry.
    if (frame.kind === BinaryKind.BlobChunk && this.closed.has(frame.streamId)) return;
    this.hold(frame);
  }

  listen(streamId: number, listener: FrameListener): () => void {
    const listeners = this.listeners.get(streamId) ?? new Set<FrameListener>();
    listeners.add(listener);
    this.listeners.set(streamId, listeners);

    const queued = this.take(streamId);
    for (const { frame } of queued) this.dispatch(frame, listeners);

    return () => {
      const current = this.listeners.get(streamId);
      if (!current) return;
      current.delete(listener);
      if (current.size === 0) this.listeners.delete(streamId);
    };
  }

  /**
   * A stream's transfer ended (done, cancelled or timed out): drop what it
   * left, and the chunks the daemon still sends for it.
   */
  close(streamId: number): void {
    this.take(streamId);
    this.closed.add(streamId);
    if (this.closed.size > MAX_CLOSED) {
      const oldest = this.closed.values().next().value;
      if (oldest !== undefined) this.closed.delete(oldest);
    }
  }

  /**
   * The daemon connection ended: its streams are over, and a restarted daemon
   * numbers new ones from the start again.
   */
  reset(): void {
    this.closed.clear();
    this.buffered.clear();
    this.heldFrames = 0;
    this.heldBytes = 0;
    this.lastChunkAt = Number.NEGATIVE_INFINITY;
    this.cancelSweep();
  }

  /** Milliseconds since a blob chunk of any stream came; infinite before one did. */
  sinceLastChunk(): number {
    return this.now() - this.lastChunkAt;
  }

  /** Frames held for streams with no listener; for tests and budgets. */
  heldCount(): { streams: number; frames: number; bytes: number } {
    return { streams: this.buffered.size, frames: this.heldFrames, bytes: this.heldBytes };
  }

  private hold(frame: DecodedFrame): void {
    const at = this.now();
    this.expire(at);
    // The payload is a view on the socket's message: copy it, so a held
    // frame keeps only its own bytes alive.
    const held = { frame: { ...frame, payload: frame.payload.slice() }, at };
    const queue = this.buffered.get(frame.streamId) ?? [];
    queue.push(held);
    this.buffered.set(frame.streamId, queue);
    this.heldFrames += 1;
    this.heldBytes += held.frame.payload.length;
    while (queue.length > this.limits.perStream) this.dropOldest(frame.streamId, queue);
    while (this.heldFrames > this.limits.totalFrames || this.heldBytes > this.limits.totalBytes) {
      if (!this.dropOldestAnywhere()) break;
    }
    this.scheduleSweep();
  }

  private take(streamId: number): HeldFrame[] {
    const queue = this.buffered.get(streamId);
    if (!queue) return [];
    this.buffered.delete(streamId);
    for (const { frame } of queue) {
      this.heldFrames -= 1;
      this.heldBytes -= frame.payload.length;
    }
    if (this.buffered.size === 0) this.cancelSweep();
    return queue;
  }

  private dropOldest(streamId: number, queue: HeldFrame[]): void {
    const dropped = queue.shift();
    if (dropped) {
      this.heldFrames -= 1;
      this.heldBytes -= dropped.frame.payload.length;
    }
    if (queue.length === 0) this.buffered.delete(streamId);
  }

  /** Drops the single oldest held frame of any stream; false when none is held. */
  private dropOldestAnywhere(): boolean {
    let oldestStream: number | null = null;
    let oldestAt = Number.POSITIVE_INFINITY;
    for (const [streamId, queue] of this.buffered) {
      const first = queue[0];
      if (first && first.at < oldestAt) {
        oldestAt = first.at;
        oldestStream = streamId;
      }
    }
    if (oldestStream === null) return false;
    const queue = this.buffered.get(oldestStream);
    if (queue) this.dropOldest(oldestStream, queue);
    return true;
  }

  private expire(now: number): void {
    const cutoff = now - this.limits.ttlMs;
    for (const [streamId, queue] of [...this.buffered]) {
      while (queue.length > 0 && (queue[0]?.at ?? now) <= cutoff) this.dropOldest(streamId, queue);
    }
    if (this.buffered.size === 0) this.cancelSweep();
  }

  private scheduleSweep(): void {
    if (this.sweepTimer !== null) return;
    this.sweepTimer = setTimeout(() => {
      this.sweepTimer = null;
      this.expire(this.now());
      if (this.buffered.size > 0) this.scheduleSweep();
    }, this.limits.ttlMs);
  }

  private cancelSweep(): void {
    if (this.sweepTimer === null) return;
    clearTimeout(this.sweepTimer);
    this.sweepTimer = null;
  }

  private dispatch(frame: DecodedFrame, listeners: Set<FrameListener>): void {
    for (const listener of [...listeners]) listener(frame);
  }
}

/**
 * Each connection's own router. Stream ids are numbered by each daemon, so
 * two computers connected at once (ADR-115), or a client rebuilt after a
 * reconnect, never share one: every client gets its router the first time
 * it moves a blob, and the router goes away with the client.
 */
const routers = new WeakMap<BinarySource, BinaryRouter>();

/** The router for `client`'s binary frames, listening from the first call. */
export function binaryRouterFor(client: BinarySource): BinaryRouter {
  let router = routers.get(client);
  if (!router) {
    const created = new BinaryRouter();
    client.onBinary((data) => created.push(data));
    client.onSessionEnd?.(() => created.reset());
    routers.set(client, created);
    router = created;
  }
  return router;
}
