import { useCallback, useEffect, useState } from "react";

import { type PreviewFailure, previewFailureDetail } from "@/features/preview/loadPreview";
import {
  type PreviewCapabilities,
  preparePreviewFrame,
  previewCapabilities,
  releasePreviewFrame,
} from "@/features/preview/previewFrame";
import type { FrameDocument } from "@/features/preview/useHtmlPreview";
import type { ForgeApi, PrArtifactRef } from "../store";
import { loadArtifactPage } from "./page";

type Loaded = {
  /** The page this answer is for: another one is still loading. */
  path: string;
  document: FrameDocument | null;
  failure: PreviewFailure | null;
  capabilities: PreviewCapabilities | null;
};

/** One page of an artifact, ready to frame. A shell keeps it until it changes. */
export function useArtifactPage(api: () => ForgeApi, artifact: PrArtifactRef, path: string) {
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [nonce, setNonce] = useState(0);
  const reload = useCallback(() => setNonce((value) => value + 1), []);

  useEffect(() => {
    void nonce;
    let cancelled = false;
    let frameUrl: string | null = null;
    const forge = api();
    void (async () => {
      const [page, capabilities] = await Promise.all([
        loadArtifactPage(path, (target, offset) => {
          // Left already: nothing more is worth reading.
          // i18n-ignore-next-line: never shown, the page is gone
          if (cancelled) return Promise.reject(new Error("closed"));
          return forge.readPrArtifact(artifact, target, offset);
        }),
        previewCapabilities(),
      ]);
      const frame =
        page.document && !cancelled ? await preparePreviewFrame(page.document.srcdoc) : null;
      if (cancelled) {
        void releasePreviewFrame(frame?.url ?? null);
        return;
      }
      frameUrl = frame?.url ?? null;
      setLoaded({
        path,
        document: page.document ? { ...page.document, frameUrl } : null,
        failure: page.failure,
        capabilities,
      });
    })().catch((cause: unknown) => {
      if (cancelled) return;
      setLoaded({
        path,
        document: null,
        failure: { kind: "loadFailed", detail: previewFailureDetail(cause) },
        capabilities: null,
      });
    });
    return () => {
      cancelled = true;
      setLoaded(null);
      void releasePreviewFrame(frameUrl);
    };
  }, [api, artifact, path, nonce]);

  return { page: loaded?.path === path ? loaded : null, reload };
}
