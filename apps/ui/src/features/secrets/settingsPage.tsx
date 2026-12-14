import { lazy, Suspense } from "react";
import { loadSecretsChunk } from "./lazy";

const Settings = lazy(() =>
  loadSecretsChunk().then((module) => ({ default: module.SecretsSettings })),
);

/** Settings → Secrets (ADR-151), with its words loaded first. */
export function SecretsSettingsPage() {
  return (
    <Suspense fallback={null}>
      <Settings />
    </Suspense>
  );
}
