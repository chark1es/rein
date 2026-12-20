import type { AttachmentId, BlobRange } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";

import { BinaryKind, binaryRouterFor } from "./frames";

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

  const download = response.download;
  const chunks: Uint8Array[] = [];
  let received = 0;

  return new Promise<DownloadedBlob>((resolve, reject) => {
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
      router.close(download.stream_id);
      options.signal?.removeEventListener("abort", abort);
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
      resolve({ bytes, mime: download.mime, name: download.name, thumbnail: download.thumbnail });
    };

    options.signal?.addEventListener("abort", abort, { once: true });
    if (options.signal?.aborted) {
      abort();
      return;
    }

    const armIdle = () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(
        () => finish(new Error(i18n.t("thread:attachments.stalled"))),
        DOWNLOAD_IDLE_TIMEOUT_MS,
      );
    };

    off = router.listen(download.stream_id, (frame) => {
      if (frame.kind !== BinaryKind.BlobChunk) return;
      if (frame.payload.length > 0) {
        chunks.push(frame.payload.slice());
        received += frame.payload.length;
      }
      if (received >= download.size) finish();
      // Each chunk proves the download is alive.
      else if (!settled) armIdle();
    });
    if (settled) return;

    armIdle();

    // An empty blob has no chunk to wait for.
    if (download.size === 0) finish();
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
  const download = await downloadBlob(client, id);
  const url = URL.createObjectURL(
    new Blob([new Uint8Array(download.bytes).buffer], { type: download.mime }),
  );
  try {
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = name || download.name || "attachment";
    anchor.rel = "noopener";
    document.body.append(anchor);
    anchor.click();
    anchor.remove();
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
  }
}
