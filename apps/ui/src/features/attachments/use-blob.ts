import { useEffect, useState } from "react";

import type { AttachmentId } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";

import { cachedBlob, deviceImage, peekBlob } from "./blobCache";
import { whenBackOnline } from "./download";

/**
 * Blobs the daemon said have no thumbnail. Remembered for the session so a
 * chip or message that mounts again (a rewound image, a restored draft) does
 * not ask again; a blob's thumbnail never appears later. Bounded, oldest out.
 */
const withoutThumbnail = new Set<AttachmentId>();
const MAX_REMEMBERED = 500;

export function hasNoThumbnail(id: AttachmentId): boolean {
  return withoutThumbnail.has(id);
}

export function rememberNoThumbnail(id: AttachmentId): void {
  withoutThumbnail.delete(id);
  withoutThumbnail.add(id);
  if (withoutThumbnail.size > MAX_REMEMBERED) {
    const oldest = withoutThumbnail.values().next().value;
    if (oldest !== undefined) withoutThumbnail.delete(oldest);
  }
}

/** An object URL of an image this device has, revoked on unmount; null when it has none. */
export function useDeviceImage(id: AttachmentId | null): string | null {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    if (id === null) return;
    let made: string | null = null;
    let disposed = false;
    void deviceImage(getClient(), id).then((blob) => {
      if (disposed || !blob) return;
      made = URL.createObjectURL(blob);
      setUrl(made);
    });
    return () => {
      disposed = true;
      if (made) URL.revokeObjectURL(made);
      setUrl(null);
    };
  }, [id]);
  return url;
}

/**
 * Resolves a content address to an object URL, revoked on unmount. The bytes
 * come from the session's cache when it has them (`blobCache.ts`), so an
 * image shown again is not downloaded again; a viewer that unmounts before
 * its download finished stops waiting, and the download stops once nobody
 * waits for it. One that failed is asked for once more each time the
 * connection comes back.
 */
export function useBlobUrl(
  id: AttachmentId,
  options: {
    thumbnail?: boolean;
    enabled?: boolean;
    /** The computer that holds the blob; the one in front when omitted. */
    client?: ReinClient | null | undefined;
  } = {},
): {
  url: string | null;
  loading: boolean;
  error: string | null;
} {
  const thumbnail = options.thumbnail ?? false;
  // Off while the daemon cannot answer; turning back on fetches again, so a
  // preview that failed while offline appears once the connection returns.
  const enabled = options.enabled ?? true;
  const client = options.client ?? null;
  const [state, setState] = useState<{
    url: string | null;
    loading: boolean;
    error: string | null;
  }>({ url: null, loading: true, error: null });

  useEffect(() => {
    let disposed = false;
    let url: string | null = null;
    if (thumbnail && hasNoThumbnail(id)) {
      setState({ url: null, loading: false, error: i18n.t("thread:attachments.loadFailed") });
      return;
    }
    const source = client ?? getClient();
    // Already here: shown at once, even while the computer is unreachable.
    const kept = peekBlob(source, id, thumbnail);
    if (kept) {
      url = URL.createObjectURL(kept);
      setState({ url, loading: false, error: null });
      return () => {
        if (url) URL.revokeObjectURL(url);
      };
    }
    setState({ url: null, loading: true, error: null });
    if (!enabled) return;

    const controller = new AbortController();
    let stopRetry: (() => void) | null = null;
    const load = () => {
      cachedBlob(source, id, { thumbnail, signal: controller.signal })
        .then((blob) => {
          if (disposed) return;
          url = URL.createObjectURL(blob);
          setState({ url, loading: false, error: null });
        })
        .catch((error: unknown) => {
          // The daemon has no thumbnail for it (or no longer has the blob):
          // asking again will not change that.
          const gone = toProtoError(error).code === "not_found";
          if (thumbnail && gone) rememberNoThumbnail(id);
          if (disposed) return;
          setState({
            url: null,
            loading: false,
            error: error instanceof Error ? error.message : i18n.t("thread:attachments.loadFailed"),
          });
          if (gone) return;
          stopRetry = whenBackOnline(source, () => {
            setState({ url: null, loading: true, error: null });
            load();
          });
        });
    };
    load();

    return () => {
      disposed = true;
      stopRetry?.();
      // Scrolled away or closed before the bytes came: stop waiting.
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  }, [id, thumbnail, enabled, client]);

  return state;
}
