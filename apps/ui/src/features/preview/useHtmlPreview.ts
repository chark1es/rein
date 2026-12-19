import { useCallback, useEffect, useRef, useState } from "react";

import type { FsFileContent, ThreadSummary } from "@/gen";
import { workspaceChanges } from "@/lib/client/fsChanges";
import { retainWorkspaceWatch } from "@/lib/client/fsWatch";
import { getClient, onAppEvent } from "@/lib/store/appStore";
import { isHtmlPath, type PreviewDocument } from "./htmlPreview";
import {
  loadPreview,
  type PreviewFailure,
  PreviewNoFileError,
  previewFailureDetail,
} from "./loadPreview";
import { preparePreviewFrame, releasePreviewFrame } from "./previewFrame";

export type { PreviewFailure } from "./loadPreview";

/** A prepared document plus the URL of the shell's preview origin, if any. */
export type FrameDocument = PreviewDocument & { frameUrl: string | null };

export type HtmlPreview = {
  /** The prepared document, once the first load succeeded. */
  document: FrameDocument | null;
  loading: boolean;
  failure: PreviewFailure | null;
  reload: () => void;
  /**
   * Counts reloads: the manual action and a change on disk. Anything that must
   * be re-asked of the shell on Reload (the WebView's capabilities) depends on
   * it.
   */
  revision: number;
};

const EMPTY: HtmlPreview = {
  document: null,
  loading: false,
  failure: null,
  reload: () => undefined,
  revision: 0,
};

async function readFile(
  host: string,
  workspace: string,
  path: string,
  bytes: boolean,
  maxBytes?: number,
): Promise<FsFileContent> {
  const response = await getClient().request({
    type: "fs_read",
    host,
    workspace,
    path,
    bytes_base64: bytes,
    ...(maxBytes === undefined ? {} : { max_bytes: maxBytes }),
  });
  if (response.type !== "fs_file") throw new PreviewNoFileError();
  return response.file;
}

/**
 * Reads one HTML file and everything it needs from the workspace, then
 * prepares the sandboxed page the Preview tab renders.
 *
 * The workspace is watched (shared with the IDE through a reference count), so
 * a write by the agent refreshes the preview without a manual reload. A
 * packaged shell gets a URL on its own preview origin; the browser gets
 * `srcdoc`.
 */
export function useHtmlPreview(thread: ThreadSummary | null, path: string | null): HtmlPreview {
  const host = thread?.host ?? null;
  const workspace = thread?.workspace_path ?? null;
  const [document, setDocument] = useState<FrameDocument | null>(null);
  const [loading, setLoading] = useState(false);
  const [failure, setFailure] = useState<PreviewFailure | null>(null);
  const [nonce, setNonce] = useState(0);
  const watchedRef = useRef<Set<string>>(new Set());
  const frameUrlRef = useRef<string | null>(null);
  const enabled = thread !== null;

  const reload = useCallback(() => setNonce((value) => value + 1), []);

  // `nonce` is the explicit reload trigger; it is intentionally not read here.
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce is a reload trigger
  useEffect(() => {
    if (!enabled || !host || !workspace || !path || !isHtmlPath(path)) {
      setDocument(null);
      setLoading(false);
      setFailure(null);
      watchedRef.current = new Set();
      return;
    }
    let cancelled = false;
    const dropFrame = () => {
      const url = frameUrlRef.current;
      frameUrlRef.current = null;
      void releasePreviewFrame(url);
    };

    void (async () => {
      setLoading(true);
      setFailure(null);
      try {
        const loaded = await loadPreview({
          path,
          read: (target, bytes, maxBytes) => readFile(host, workspace, target, bytes, maxBytes),
        });
        if (cancelled) return;
        watchedRef.current = new Set(loaded.watched);
        if (!loaded.document) {
          dropFrame();
          setDocument(null);
          setFailure(loaded.failure);
          return;
        }
        const frame = await preparePreviewFrame(loaded.document.srcdoc);
        if (cancelled) {
          // The load was replaced or the panel closed while the shell was
          // storing the document: release the URL instead of leaking it.
          void releasePreviewFrame(frame?.url ?? null);
          return;
        }
        const released = frameUrlRef.current;
        frameUrlRef.current = frame?.url ?? null;
        if (released && released !== frameUrlRef.current) void releasePreviewFrame(released);
        setDocument({ ...loaded.document, frameUrl: frame?.url ?? null });
      } catch (cause) {
        if (cancelled) return;
        dropFrame();
        setDocument(null);
        setFailure({ kind: "loadFailed", detail: previewFailureDetail(cause) });
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [enabled, host, workspace, path, nonce]);

  // A shell keeps the document in memory until the preview closes or is
  // replaced; the hook is the one that knows when that happens.
  useEffect(
    () => () => {
      const url = frameUrlRef.current;
      frameUrlRef.current = null;
      void releasePreviewFrame(url);
    },
    [],
  );

  // The IDE and the preview share one watch per workspace; the refcount means
  // one view unmounting does not stop the other from seeing changes.
  useEffect(() => {
    if (!host || !workspace || !path) return;
    return retainWorkspaceWatch(host, workspace);
  }, [host, workspace, path]);

  // The app-level bus survives a client rebuild (sign-in, pairing, a machine
  // switch, offline recovery), so the mounted preview keeps reloading after
  // the transport is replaced. A listener on the client captured at mount
  // would stop seeing changes with that client.
  useEffect(() => {
    if (!workspace || !path) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = onAppEvent((envelope) => {
      const seen = workspaceChanges(envelope.event, workspace);
      if (!seen) return;
      // A rescan means changes were lost: reload, since one may be ours.
      const ours =
        seen.rescan || seen.changes.some((change) => watchedRef.current.has(change.path));
      if (!ours) return;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => setNonce((value) => value + 1), 200);
    });
    return () => {
      off();
      if (timer) clearTimeout(timer);
    };
  }, [workspace, path]);

  if (!thread || !path) return EMPTY;
  return { document, loading, failure, reload, revision: nonce };
}
