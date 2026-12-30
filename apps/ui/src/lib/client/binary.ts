/**
 * Binary frame header shared with `rein-protocol` (ADR-007).
 *
 * ```text
 * 0  2  magic    b"H4"
 * 2  1  version  1
 * 3  1  kind     1 pty_output, 2 pty_snapshot, 3 pty_input, ...
 * 4  4  stream   u32 little-endian
 * 8  8  seq      u64 little-endian
 * 16 …  payload
 * ```
 *
 * The UI only needs the low 32 bits of `seq` in practice (a terminal never
 * produces four billion chunks in one run), but it decodes the full value so
 * the ack it sends back matches what the daemon recorded.
 */

export const BINARY_HEADER_LEN = 16;
export const BINARY_MAGIC = [0x48, 0x34] as const;

export const BinaryKind = {
  PtyOutput: 1,
  PtySnapshot: 2,
  PtyInput: 3,
  BlobChunk: 4,
  Ack: 5,
  Resize: 6,
  /** Preview tunnel bytes, either way; an empty payload is a half-close (ADR-158). */
  TunnelData: 7,
  /** Preview tunnel credit: `seq` is the running total consumed (ADR-158). */
  TunnelAck: 8,
  /**
   * A JPEG still of a watched device's screen, daemon to client; the client
   * answers with an empty one carrying the `seq` it drew (ADR-153).
   */
  DeviceFrame: 9,
  /**
   * One slice of a large terminal snapshot, sent only to a viewer that asked
   * for `snapshot_parts`. The payload starts with the slice's byte offset and
   * the snapshot's total size as little-endian u32s (ADR-192).
   */
  PtySnapshotPart: 10,
  /**
   * A JPEG still of a tab of the computer's own browser, daemon to client; the
   * client answers with an empty one carrying the `seq` it drew (ADR-283).
   */
  BrowserFrame: 11,
  PtyPasteResult: 12,
} as const;

export type BinaryKindValue = (typeof BinaryKind)[keyof typeof BinaryKind];

/**
 * Flag in the `seq` field of a `PtyInput` frame.
 *
 * Input frames have no sequence, so `seq` carries flags. Bit 0 marks xterm's
 * own answer to a terminal query; an older daemon ignores `seq` for input and
 * writes the answer as ordinary input, exactly as every viewer used to.
 */
export const PTY_INPUT_REPLY = 1;

/** Shift of the output position in a reply input frame's `seq` flag word. */
export const PTY_INPUT_POSITION_SHIFT = 1;

/** Bits the output position occupies after the reply flag. */
export const PTY_INPUT_POSITION_BITS = 32;

/** Largest output position the flag word can carry. */
export const PTY_INPUT_POSITION_MAX = 2 ** PTY_INPUT_POSITION_BITS - 1;

/**
 * Shift of the answer ordinal in a reply input frame's `seq` flag word.
 *
 * One chunk can carry several queries and xterm answers each separately, so
 * the ordinal keeps two queries that start in the same chunk distinct.
 */
export const PTY_INPUT_ORDINAL_SHIFT = PTY_INPUT_POSITION_SHIFT + PTY_INPUT_POSITION_BITS;

/** Bits the answer ordinal occupies after the position. */
export const PTY_INPUT_ORDINAL_BITS = 20;

/** Largest answer ordinal the flag word can carry. */
export const PTY_INPUT_ORDINAL_MAX = 2 ** PTY_INPUT_ORDINAL_BITS - 1;

/**
 * Packs a marked reply's output position and answer ordinal into an input
 * frame's `seq` field.
 *
 * `position` is the output chunk that carried the query's first byte, so every
 * viewer that parsed that chunk names the answer the same way; a viewer whose
 * snapshot already contained the query's first byte never saw the query and
 * cannot answer it. `ordinal` is the answer's index among the queries that
 * start in that chunk.
 * Both fields stay within `Number.MAX_SAFE_INTEGER`.
 *
 * A value outside the encoding's range falls back to an unpositioned reply
 * rather than wrapping into another field; that only happens after four
 * billion output chunks or a million answers in one chunk, where the old
 * single-reply behaviour is the safe choice.
 */
export function ptyInputReplySeq(position: number, ordinal = 0): number {
  if (
    !Number.isInteger(position) ||
    position <= 0 ||
    position > PTY_INPUT_POSITION_MAX ||
    !Number.isInteger(ordinal) ||
    ordinal < 0 ||
    ordinal > PTY_INPUT_ORDINAL_MAX
  ) {
    return PTY_INPUT_REPLY;
  }
  return ordinal * 2 ** PTY_INPUT_ORDINAL_SHIFT + position * 2 ** PTY_INPUT_POSITION_SHIFT + 1;
}

export type BinaryFrame = {
  kind: BinaryKindValue;
  streamId: number;
  /** Safe integer; sequences stay below `Number.MAX_SAFE_INTEGER`. */
  seq: number;
  payload: Uint8Array;
};

export function encodeBinaryFrame(frame: BinaryFrame): Uint8Array {
  const bytes = new Uint8Array(BINARY_HEADER_LEN + frame.payload.length);
  bytes[0] = BINARY_MAGIC[0];
  bytes[1] = BINARY_MAGIC[1];
  bytes[2] = 1;
  bytes[3] = frame.kind;
  new DataView(bytes.buffer).setUint32(4, frame.streamId, true);
  const view = new DataView(bytes.buffer);
  view.setUint32(8, frame.seq >>> 0, true);
  view.setUint32(12, Math.floor(frame.seq / 0x1_0000_0000), true);
  bytes.set(frame.payload, BINARY_HEADER_LEN);
  return bytes;
}

export function decodeBinaryFrame(input: ArrayBuffer | Uint8Array): BinaryFrame | null {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (bytes.length < BINARY_HEADER_LEN) return null;
  if (bytes[0] !== BINARY_MAGIC[0] || bytes[1] !== BINARY_MAGIC[1]) return null;
  if (bytes[2] !== 1) return null;
  const kind = bytes[3];
  if (kind === undefined || kind < 1 || kind > BinaryKind.PtyPasteResult) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const streamId = view.getUint32(4, true);
  const low = view.getUint32(8, true);
  const high = view.getUint32(12, true);
  const seq = high * 0x1_0000_0000 + low;
  return {
    kind: kind as BinaryKindValue,
    streamId,
    seq,
    payload: bytes.subarray(BINARY_HEADER_LEN),
  };
}

export type IncomingFrame =
  | { kind: "output"; seq: number; data: Uint8Array }
  | { kind: "snapshot"; seq: number; ansi: string }
  | { kind: "unknown" };

/**
 * Classifies a binary frame for one terminal stream.
 *
 * Frames for other streams are ignored: one socket may carry several
 * terminals, each with its own sequence space.
 */
export function classifyFrame(frame: BinaryFrame, streamId: number): IncomingFrame {
  if (frame.streamId !== streamId) return { kind: "unknown" };
  if (frame.kind === BinaryKind.PtyOutput) {
    return { kind: "output", seq: frame.seq, data: frame.payload };
  }
  if (frame.kind === BinaryKind.PtySnapshot) {
    return {
      kind: "snapshot",
      seq: frame.seq,
      ansi: new TextDecoder().decode(frame.payload),
    };
  }
  return { kind: "unknown" };
}

/** Largest snapshot the daemon sends, and so the most a viewer will join. */
export const SNAPSHOT_PARTS_MAX_BYTES = 8 * 1024 * 1024;

/** Bytes before the data in a `PtySnapshotPart` payload. */
const SNAPSHOT_PART_HEADER_LEN = 8;

/**
 * Joins the `PtySnapshotPart` frames of one snapshot (ADR-192).
 *
 * Parts arrive in order on one ordered socket, all at the snapshot's sequence.
 * A gap or a different total invalidates a transfer. Another viewer can
 * replace it with a newer snapshot starting at offset zero. Ignore stale
 * parts and orphaned tails so they cannot interrupt that replacement.
 * Only a complete snapshot is returned, so the terminal resets once.
 */
export class SnapshotAssembler {
  private seq = -1;
  private total = 0;
  private filled = 0;
  private buffer: Uint8Array | null = null;

  /** Adds one part; returns the whole snapshot once its last byte arrived. */
  accept(frame: BinaryFrame): Uint8Array | null {
    const payload = frame.payload;
    if (payload.length < SNAPSHOT_PART_HEADER_LEN) {
      this.clear();
      return null;
    }
    const view = new DataView(payload.buffer, payload.byteOffset, SNAPSHOT_PART_HEADER_LEN);
    const offset = view.getUint32(0, true);
    if (frame.seq < this.seq || (frame.seq !== this.seq && offset !== 0)) return null;
    const total = view.getUint32(4, true);
    const data = payload.subarray(SNAPSHOT_PART_HEADER_LEN);
    const continues =
      this.buffer !== null &&
      frame.seq === this.seq &&
      total === this.total &&
      offset === this.filled;
    if (!continues) {
      this.clear();
      if (offset !== 0 || total > SNAPSHOT_PARTS_MAX_BYTES) return null;
      this.seq = frame.seq;
      this.total = total;
      this.buffer = new Uint8Array(total);
    }
    const buffer = this.buffer;
    if (!buffer || this.filled + data.length > this.total) {
      this.clear();
      return null;
    }
    buffer.set(data, this.filled);
    this.filled += data.length;
    if (this.filled < this.total) return null;
    this.clear();
    return buffer;
  }

  /** Forgets a partly joined snapshot. */
  clear(): void {
    this.seq = -1;
    this.total = 0;
    this.filled = 0;
    this.buffer = null;
  }
}

/**
 * Tracks the highest contiguous chunk the terminal has finished writing and
 * returns the sequence to acknowledge. Chunks must be applied in order; a gap
 * waits for the missing chunk rather than acknowledging past it.
 */
export class AckTracker {
  private lastApplied: number;
  private ackPending = false;

  constructor(startSeq: number) {
    this.lastApplied = startSeq;
  }

  /** Records a chunk that xterm finished writing, in stream order. */
  applied(seq: number): void {
    if (seq <= this.lastApplied) return;
    this.lastApplied = seq;
    this.ackPending = true;
  }

  /** Replaces the applied position after a resync snapshot. */
  reset(seq: number): void {
    this.lastApplied = Math.max(this.lastApplied, seq);
    this.ackPending = true;
  }

  /** Returns an ack value only when it advanced since the previous call. */
  takeAck(): number | null {
    if (!this.ackPending) return null;
    this.ackPending = false;
    return this.lastApplied;
  }

  get position(): number {
    return this.lastApplied;
  }
}
