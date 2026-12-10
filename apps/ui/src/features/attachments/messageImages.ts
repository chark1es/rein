import type { Attachment, BlobInfo, MessageImageUnavailable } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { clientFor, getClient } from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";

/**
 * An image an agent showed by path, as the thread's daemon answered for it
 * (ADR-128). `refused` covers a daemon that does not know the request yet and
 * a path it would not serve: either way there is nothing to show.
 */
export type ResolvedImage =
  | { state: "ready"; blob: BlobInfo }
  | { state: "unavailable"; reason: MessageImageUnavailable | "refused"; name: string };

/**
 * Answers already given, per computer, thread and path. A message that
 * scrolls back into view (the stream is virtualised) or mounts again asks no
 * second time. Failed requests (offline, a timeout) are not kept, so the next
 * mount tries again. Bounded, oldest out.
 */
const answered = new Map<string, Promise<ResolvedImage>>();
const MAX_ANSWERED = 300;

/** The client of the computer a thread lives on, or null when it is not connected. */
export function threadClient(threadId: string): ReinClient | null {
  const { machine } = splitThreadId(threadId);
  return machine === null ? getClient() : clientFor(machine);
}

function nameOf(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
}

export function resolveMessageImage(threadId: string, path: string): Promise<ResolvedImage> {
  const key = `${threadId}\u0000${path}`;
  const known = answered.get(key);
  if (known) return known;
  const client = threadClient(threadId);
  // i18n-ignore-next-line: never shown; the image shows its own fallback
  if (!client) return Promise.reject(new Error("The thread's computer is not connected."));
  const { threadId: own } = splitThreadId(threadId);
  const pending = client
    .request({ type: "resolve_message_image", thread_id: own, path })
    .then((response): ResolvedImage => {
      if (response.type !== "message_image") {
        return { state: "unavailable", reason: "refused", name: nameOf(path) };
      }
      const image = response.image;
      return image.state === "ready"
        ? { state: "ready", blob: image.blob }
        : { state: "unavailable", reason: image.reason, name: image.name };
    })
    .catch((error: unknown): ResolvedImage => {
      const code = toProtoError(error).code;
      // A refusal is the daemon's answer. Only an older daemon's is kept: a
      // message the daemon has not recorded yet may name the path next time.
      if (code === "forbidden" || code === "not_implemented" || code === "invalid_request") {
        if (code === "forbidden") answered.delete(key);
        return { state: "unavailable", reason: "refused", name: nameOf(path) };
      }
      answered.delete(key);
      throw error;
    });
  answered.set(key, pending);
  if (answered.size > MAX_ANSWERED) {
    const oldest = answered.keys().next().value;
    if (oldest !== undefined) answered.delete(oldest);
  }
  return pending;
}

/** The blob as the image viewer pages it: it shows attachments. */
export function blobAsAttachment(blob: BlobInfo): Attachment {
  return { id: blob.id, name: blob.name, mime: blob.mime, size: blob.size, local_path: "" };
}

/** Tests start from an empty memory. */
export function forgetResolvedImages(): void {
  answered.clear();
}
