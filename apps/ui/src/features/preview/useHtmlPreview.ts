import { useCallback, useEffect, useRef, useState } from "react";

import type { FsFileContent, ThreadSummary } from "@/gen";
import { workspaceChanges } from "@/lib/client/fsChanges";
import { retainWorkspaceWatch } from "@/lib/client/fsWatch";
import { getClient, onAppEvent } from "@/lib/store/appStore";
import { isHtmlPath, type PreviewDocument, previewBridge } from "./htmlPreview";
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

/** The bridge appended by the preview builder has a fresh token on each read. */
function pageBeforeBridge(page: PreviewDocument): string {
  const bridge = previewBridge(page.token);
  return page.srcdoc.endsWith(bridge) ? page.srcdoc.slice(0, -bridge.length) : page.srcdoc;
}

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
  /** What changed during the load under way, whose files are not known yet. */
  const changedRef = useRef<Set<string> | null>(null);
  const frameUrlRef = useRef<string | null>(null);
  const displayed = useRef<FrameDocument | null>(null);
  const rechecking = useRef(false);
  const enabled = thread !== null;

  const reload = useCallback(() => {
    rechecking.current = false;
    setNonce((value) => value + 1);
  }, []);

  // Register before the read effect below. The daemon handles fs_watch and
  // fs_read in request order, so even the first read is covered. The IDE
  // and preview share the watch until both views release it.
  //
  // The app-level bus survives a client rebuild (sign-in, pairing, a machine
  // switch, offline recovery), so the mounted preview keeps reloading after
  // the transport is replaced. A listener on the client captured at mount
  // would stop seeing changes with that client.
  useEffect(() => {
    if (!host || !workspace || !path || !isHtmlPath(path)) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const reloadSoon = () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        rechecking.current = true;
        setNonce((value) => value + 1);
      }, 200);
    };
    const off = onAppEvent((envelope) => {
      const seen = workspaceChanges(envelope.event, workspace);
      if (!seen) return;
      // A rescan means changes were lost: reload, since one may be ours.
      if (seen.rescan || seen.changes.some((change) => watchedRef.current.has(change.path))) {
        reloadSoon();
        return;
      }
      for (const change of seen.changes) changedRef.current?.add(change.path);
    });
    // Nor were the changes made while the connection was away ever sent.
    const release = retainWorkspaceWatch(host, workspace, reloadSoon);
    return () => {
      displayed.current = null;
      rechecking.current = false;
      off();
      release();
      if (timer) clearTimeout(timer);
    };
  }, [host, workspace, path]);

  // `nonce` is the explicit reload trigger; it is intentionally not read here.
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce is a reload trigger
  useEffect(() => {
    if (!enabled || !host || !workspace || !path || !isHtmlPath(path)) {
      const url = frameUrlRef.current;
      frameUrlRef.current = null;
      if (url) void releasePreviewFrame(url);
      setDocument(null);
      setLoading(false);
      setFailure(null);
      watchedRef.current = new Set();
      return;
    }
    let cancelled = false;
    const previous = rechecking.current ? displayed.current : null;
    rechecking.current = false;
    const changed = new Set<string>();
    changedRef.current = changed;
    const dropFrame = () => {
      displayed.current = null;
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
        changedRef.current = null;
        if (loaded.watched.some((file) => changed.has(file))) {
          // It may have been read before it changed.
          setNonce((value) => value + 1);
          return;
        }
        if (!loaded.document) {
          dropFrame();
          setDocument(null);
          setFailure(loaded.failure);
          return;
        }
        // Keep the live frame's scroll position and form inputs across an
        // unchanged rescan. An explicit Reload always makes a fresh frame.
        if (previous && pageBeforeBridge(previous) === pageBeforeBridge(loaded.document)) {
          const { inlined, missing } = loaded.document;
          displayed.current = { ...previous, inlined, missing };
          setDocument(displayed.current);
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
        displayed.current = { ...loaded.document, frameUrl: frame?.url ?? null };
        setDocument(displayed.current);
      } catch (cause) {
        if (cancelled) return;
        changedRef.current = null;
        dropFrame();
        setDocument(null);
        setFailure({ kind: "loadFailed", detail: previewFailureDetail(cause) });
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();

    return () => {
      cancelled = true;
      changedRef.current = null;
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

  if (!thread || !path) return EMPTY;
  return { document, loading, failure, reload, revision: nonce };
}
