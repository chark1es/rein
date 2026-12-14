import { lazy, Suspense } from "react";
import type { SecretRequestItem } from "@/lib/store/projection";

/*
 * The secret card and Settings → Secrets load on demand with their words and
 * styles (ADR-151). The startup bundle carries only this wrapper; Settings
 * (itself loaded on demand) has its own in `settingsPage.tsx`.
 */

/** The chunk, with its words loaded, fetched once for both. */
let chunk: Promise<typeof import("./chunk")> | null = null;
export function loadSecretsChunk() {
  chunk ??= import("./chunk").then(async (module) => {
    await module.ready();
    return module;
  });
  return chunk;
}

const Card = lazy(() => loadSecretsChunk().then((module) => ({ default: module.SecretCard })));

/** A secret card in the transcript. */
export function SecretCardItem(props: { item: SecretRequestItem; threadId: string }) {
  return (
    <Suspense fallback={null}>
      <Card {...props} />
    </Suspense>
  );
}
