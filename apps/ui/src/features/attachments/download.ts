import type { AttachmentId, BlobRange, HostId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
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
 * going as long as its bytes keep coming.
 */
export const DOWNLOAD_IDLE_TIMEOUT_MS = 30_000;

/**
 * Streams one blob (or its thumbnail) from the daemon.
 *
 * `GetBlob` answers with JSON metadata and a binary stream id; the router
 * buffers chunks that overtake the response, so a small blob that arrives in
 * the same tick is still collected.
 */
export async function downloadBlob(
  client: ReinClient,
  id: AttachmentId,
  options: { thumbnail?: boolean; signal?: AbortSignal; range?: BlobRange } = {},
): Promise<DownloadedBlob> {
  const router = binaryRouterFor(client);
  const response = await client.request({
    type: "get_blob",
    id,
    range: options.range ?? null,
    thumbnail: options.thumbnail ?? false,
  });
  if (response.type !== "blob") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
    throw new Error("The daemon answered the blob request with an unexpected response.");
  }
  const { download } = response;
  const bytes = await collect(router, download, options.signal);
  return { bytes, mime: download.mime, name: download.name, thumbnail: download.thumbnail };
}

/**
 * Streams one workspace file from a daemon that reports `fs_download`
 * (ADR-256), however many frames it takes.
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
  return { bytes: await collect(router, response), name: response.name };
}

/** Collects a stream the daemon announced, until all its bytes are here. */
function collect(
  router: BinaryRouter,
  { stream_id, size }: { stream_id: number; size: number },
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  let received = 0;

  return new Promise<Uint8Array>((resolve, reject) => {
    let settled = false;
    let off: () => void = () => undefined;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const abort = () => finish(new Error(i18n.t("thread:attachments.cancelled")));
    const finish = (error?: Error) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      off();
      // Chunks still on their way for a finished, cancelled or stalled
      // download have no one to claim them.
      router.close(stream_id);
      signal?.removeEventListener("abort", abort);
      if (error) {
        reject(error);
        return;
      }
      const bytes = new Uint8Array(received);
      let offset = 0;
      for (const chunk of chunks) {
        bytes.set(chunk, offset);
        offset += chunk.length;
      }
      resolve(bytes);
    };

    signal?.addEventListener("abort", abort, { once: true });
    if (signal?.aborted) {
      abort();
      return;
    }

    const stalled = () => finish(new Error(i18n.t("thread:attachments.stalled")));
    const armIdle = () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(stalled, DOWNLOAD_IDLE_TIMEOUT_MS);
    };

    off = router.listen(stream_id, (frame) => {
      if (frame.kind !== BinaryKind.BlobChunk) return;
      // An empty chunk ends a file the daemon could not read to its end.
      if (frame.payload.length === 0) {
        stalled();
        return;
      }
      chunks.push(frame.payload.slice());
      received += frame.payload.length;
      if (received >= size) finish();
      // Each chunk proves the download is alive.
      else if (!settled) armIdle();
    });
    // Chunks that were waiting have already ended it.
    if (settled) {
      off();
      return;
    }

    armIdle();

    // An empty file has no chunk to wait for.
    if (size === 0) finish();
  });
}

/**
 * Whether the daemon still holds a blob, by asking for its first byte. A
 * reference kept across a reload can outlive the blob: unsent uploads are
 * swept after a grace window. Resolves false only when the daemon says the
 * blob is gone; any other failure (offline, a timeout) throws.
 */
export async function blobExists(client: ReinClient, id: AttachmentId): Promise<boolean> {
  try {
    await downloadBlob(client, id, { range: { offset: 0, length: 1 } });
    return true;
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
