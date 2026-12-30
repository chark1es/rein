import type { AttachmentId, BlobDownload, BlobRange, HostId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, clientSource, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";

import { BinaryKind, type BinaryRouter, binaryRouterFor } from "./frames";

export type DownloadedBlob = {
  bytes: Uint8Array;
  mime: string;
  name: string;
  thumbnail: boolean;
};

/**
 * How long a download may go without a chunk before it counts as stalled.
 * An idle limit, not a total one: a large original on a slow link keeps
 * going as long as its bytes keep coming. Not counted while every path to the
 * daemon is down: the session, and the stream in it, can still resume.
 */
export const DOWNLOAD_IDLE_TIMEOUT_MS = 30_000;

// Eight blobs and eight workspace files can take turns on one connection.
// A second machine on the same socket can double the time between local
// records. Measure that delay here, without counting its traffic as ours.
type Rotation = { count: number; last: number | null; recordMs: number };
const collecting = new WeakMap<BinaryRouter, Rotation>();

function rotationIntervals(activity: Rotation): number {
  const streams = Math.min(16, activity.count);
  return Math.max(4, Math.ceil((streams * activity.recordMs) / DOWNLOAD_IDLE_TIMEOUT_MS));
}

/** Lost connections in a row, with no new byte between them, before giving up. */
const MAX_CUTS = 3;

/** What of a stream is here so far. */
type Parts = { chunks: Uint8Array[]; length: number };

/**
 * Bytes of an original asked for at a time. Older paired daemons can fill
 * their retransmit window and overflow queue with one large request. Keep
 * using ranges with newer daemons too. They pace all downloads together,
 * while a range also bounds how much can arrive after local cancellation.
 */
export const DOWNLOAD_PIECE_BYTES = 1024 * 1024;

/**
 * Streams one blob (or its thumbnail) from the daemon.
 *
 * `GetBlob` answers with JSON metadata and a binary stream id; the router
 * buffers chunks that overtake the response, so a small blob that arrives in
 * the same tick is still collected.
 *
 * A stream ends with its daemon connection. The bytes behind an id never
 * change, so what came before stays, and only the rest is asked for once the
 * client is connected again. A thumbnail comes whole or starts over: the
 * daemon makes it, and one updated meanwhile may make another.
 */
export async function downloadBlob(
  client: ReinClient,
  id: AttachmentId,
  options: { thumbnail?: boolean; signal?: AbortSignal; range?: BlobRange } = {},
): Promise<DownloadedBlob> {
  const { signal } = options;
  const thumbnail = options.thumbnail ?? false;
  const start = options.range?.offset ?? 0;
  const end = start + (options.range?.length ?? Number.POSITIVE_INFINITY);
  const router = binaryRouterFor(client);
  const parts: Parts = { chunks: [], length: 0 };
  let first: BlobDownload | null = null;
  let cuts = 0;
  for (;;) {
    if (signal?.aborted) throw cancelled();
    const held = parts.length;
    const offset = start + held;
    const length = Math.min(DOWNLOAD_PIECE_BYTES, end - offset);
    const range: BlobRange | null = thumbnail ? (options.range ?? null) : { offset, length };
    try {
      const response = await client.request({ type: "get_blob", id, range, thumbnail });
      if (response.type !== "blob") {
        // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
        throw new Error("The daemon answered the blob request with an unexpected response.");
      }
      // Typed here: `first` below feeds the next request, whose type would circle back.
      const download: BlobDownload = response.download;
      if (!thumbnail && (download.offset !== offset || download.size > length)) {
        // i18n-ignore-next-line: a range nobody asked for is a bug, not a state
        throw new Error("The daemon answered the blob request with the wrong bytes.");
      }
      if (!first || thumbnail) first = download;
      if (
        client.ownsDownload(response) &&
        (await collect(client, router, download, parts, signal)) === "whole"
      ) {
        // A piece shorter than asked for is the blob's last one.
        if (thumbnail || download.size < length || start + parts.length >= end) {
          return {
            bytes: join(parts),
            mime: first.mime,
            name: first.name,
            thumbnail: first.thumbnail,
          };
        }
        cuts = 0;
        continue;
      }
    } catch (error) {
      // A first request that fails holds nothing worth waiting for.
      if (!first || !lostConnection(client, error)) throw error;
    }
    if (thumbnail) clear(parts);
    cuts = parts.length > held ? 1 : cuts + 1;
    if (cuts > MAX_CUTS || !(await untilOnline(client, signal))) {
      throw signal?.aborted ? cancelled() : connectionLost(client);
    }
  }
}

/**
 * Streams one workspace file from a daemon that reports `fs_download`
 * (ADR-256), however many frames it takes. A lost connection fails it at
 * once: the file may have changed since, and there is no range to ask for.
 */
export async function downloadFile(
  client: ReinClient,
  file: { host: HostId; workspace: string; path: string },
): Promise<{ bytes: Uint8Array; name: string }> {
  const router = binaryRouterFor(client);
  const response = await client.request({ type: "fs_download", ...file });
  if (response.type !== "fs_download") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
    throw new Error("The daemon answered the download with an unexpected response.");
  }
  const parts: Parts = { chunks: [], length: 0 };
  if (
    !client.ownsDownload(response) ||
    (await collect(client, router, response, parts)) === "cut"
  ) {
    throw connectionLost(client);
  }
  return { bytes: join(parts), name: response.name };
}

function clear(parts: Parts): void {
  parts.chunks = [];
  parts.length = 0;
}

function join(parts: Parts): Uint8Array {
  const bytes = new Uint8Array(parts.length);
  let offset = 0;
  for (const chunk of parts.chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes;
}

function cancelled(): Error {
  return new Error(i18n.t("threadShell:attachments.cancelled"));
}

/** The connection a download was on is gone, worded as the client words it. */
function connectionLost(client: ReinClient): ReinRequestError {
  return new ReinRequestError(client.getSnapshot().error ?? clientProto("internal", "closed"));
}

/** Whether `error` is the connection going away rather than a refusal. */
function lostConnection(client: ReinClient, error: unknown): boolean {
  const kind = clientSource(toProtoError(error))?.kind;
  if (!kind || kind === "unexpected" || kind === "unreadable") return false;
  return (
    kind === "notConnected" ||
    kind === "handshakeTimeout" ||
    client.getSnapshot().status !== "online"
  );
}

/**
 * Waits for the connection to be online again. False when it will not come
 * back by itself (signed out, replaced) or `signal` aborted.
 */
function untilOnline(client: ReinClient, signal?: AbortSignal): Promise<boolean> {
  return new Promise((resolve) => {
    let off: () => void = () => undefined;
    const settle = (online: boolean) => {
      off();
      signal?.removeEventListener("abort", stop);
      resolve(online);
    };
    const stop = () => settle(false);
    const check = () => {
      const { status, nextRetryAt } = client.getSnapshot();
      if (status === "online") settle(true);
      else if (status === "offline" && nextRetryAt == null) settle(false);
    };
    off = client.onStatus(check);
    signal?.addEventListener("abort", stop, { once: true });
    if (signal?.aborted) stop();
    else check();
  });
}

/**
 * Calls `run` once, the next time the connection comes back: at once after it
 * was down when this was called, else after the next drop. Covers a path that
 * returned inside its session too, which no handshake follows.
 */
export function whenBackOnline(client: ReinClient, run: () => void): () => void {
  let away = client.getSnapshot().status !== "online";
  const off = client.onStatus(({ status }) => {
    if (status !== "online") {
      away = true;
    } else if (away) {
      off();
      run();
    }
  });
  return off;
}

/**
 * Collects a stream the daemon announced into `parts`: `whole` once all its
 * bytes are here, `cut` when its daemon connection ended first.
 */
function collect(
  client: ReinClient,
  router: BinaryRouter,
  { stream_id, size }: { stream_id: number; size: number },
  parts: Parts,
  signal?: AbortSignal,
): Promise<"whole" | "cut"> {
  return new Promise((resolve, reject) => {
    let settled = false;
    let cut = false;
    let received = 0;
    let nextSeq = 0;
    let quietIntervals = 0;
    let rotation = 0;
    const activity = collecting.get(router) ?? { count: 0, last: null, recordMs: 15_000 };
    let online = client.getSnapshot().status === "online";
    let timer: ReturnType<typeof setTimeout> | null = null;
    const offs: Array<() => void> = [];
    const settle = (finish: () => void) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      for (const off of offs) off();
      // Chunks still on their way for a finished, cancelled or stalled
      // download have no one to claim them. After a cut none come, and the
      // next daemon connection may use the id again.
      if (!cut) router.close(stream_id);
      signal?.removeEventListener("abort", abort);
      finish();
    };
    const abort = () => settle(() => reject(cancelled()));
    const stalled = () =>
      settle(() => reject(new Error(i18n.t("threadShell:attachments.stalled"))));
    const quiet = () => {
      // A stream may be waiting for its first turn, or for the next
      // rotation of active streams. Remember the longest rotation even
      // if the downloads ahead of this one finish before its next turn.
      rotation = Math.max(rotation, rotationIntervals(activity));
      quietIntervals += 1;
      const chunk = router.sinceLastChunk() < DOWNLOAD_IDLE_TIMEOUT_MS;
      // A thread response can occupy the connection for longer than a
      // whole idle period. Only recent bulk data earns this bounded wait.
      const age = Date.now() - (client.bulkProgressAt?.() ?? -Infinity);
      const progress = chunk || (age >= 0 && age < DOWNLOAD_IDLE_TIMEOUT_MS);
      if ((received === 0 && chunk) || (progress && quietIntervals < rotation)) {
        armIdle();
      } else {
        stalled();
      }
    };

    signal?.addEventListener("abort", abort, { once: true });
    if (signal?.aborted) {
      abort();
      return;
    }
    // An empty file has no chunk to wait for.
    if (size === 0) {
      settle(() => resolve("whole"));
      return;
    }

    activity.count += 1;
    collecting.set(router, activity);
    offs.push(() => {
      activity.count -= 1;
      if (!activity.count) collecting.delete(router);
    });
    const armIdle = () => {
      if (timer) clearTimeout(timer);
      timer = online ? setTimeout(quiet, DOWNLOAD_IDLE_TIMEOUT_MS) : null;
    };
    offs.push(
      client.onSessionEnd(() => {
        cut = true;
        settle(() => resolve("cut"));
      }),
    );
    offs.push(
      client.onStatus(({ status }) => {
        const now = status === "online";
        // Told on every latency reading too: only a change counts.
        if (now === online) return;
        online = now;
        quietIntervals = 0;
        armIdle();
      }),
    );
    armIdle();

    const off = router.listen(stream_id, (frame) => {
      if (settled || frame.kind !== BinaryKind.BlobChunk) return;
      const { length } = frame.payload;
      // An empty chunk ends a file the daemon could not read to its end. A
      // missing or extra piece would put every later byte in the wrong place.
      if (length === 0 || frame.seq !== nextSeq || received + length > size) {
        stalled();
        return;
      }
      nextSeq += 1;
      quietIntervals = 0;
      const now = Date.now();
      if (activity.last !== null) {
        // Leave room for jitter, up to one idle period per active stream.
        const gap = now - activity.last;
        activity.recordMs = Math.min(
          DOWNLOAD_IDLE_TIMEOUT_MS,
          Math.max(activity.recordMs, gap * 1.5),
        );
      }
      activity.last = now;
      rotation = rotationIntervals(activity);
      parts.chunks.push(frame.payload.slice());
      parts.length += length;
      received += length;
      if (received === size) settle(() => resolve("whole"));
      // Each chunk proves the download is alive.
      else armIdle();
    });
    // Chunks that were waiting may have ended it already.
    if (settled) off();
    else offs.push(off);
  });
}

/**
 * Whether the daemon still holds a blob, by asking for none of its bytes: the
 * answer alone says so, without waiting behind other downloads. A reference
 * kept across a reload can outlive the blob: unsent uploads are swept after a
 * grace window. Resolves false only when the daemon says the blob is gone; any
 * other failure (offline, a timeout) throws.
 */
export async function blobExists(client: ReinClient, id: AttachmentId): Promise<boolean> {
  try {
    const range: BlobRange = { offset: 0, length: 0 };
    const response = await client.request({ type: "get_blob", id, range, thumbnail: false });
    return response.type === "blob";
  } catch (error) {
    if (toProtoError(error).code === "not_found") return false;
    throw error;
  }
}

/** Downloads a blob to the user's machine through a temporary anchor. */
export async function saveBlob(client: ReinClient, id: AttachmentId, name: string): Promise<void> {
  const { bytes, mime, name: stored } = await downloadBlob(client, id);
  saveFile(new Blob([bytes as BlobPart], { type: mime }), name || stored || "attachment");
}

/** Hands a file to the browser's own download. */
export function saveFile(file: Blob, name: string): void {
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 30_000);
}
