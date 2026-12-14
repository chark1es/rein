import { lazy, Suspense } from "react";
import type { SecretRequestItem } from "@/lib/store/projection";

/*
 * The secret card and Settings → Secrets load on demand with their words and
 * styles (ADR-151); the startup bundle carries only these two wrappers.
 */

const Card = lazy(() =>
  import("./SecretCard").then(async (module) => {
    await module.ready();
    return { default: module.SecretCard };
  }),
);

const Settings = lazy(() =>
  import("./SecretsSettings").then(async (module) => {
    await module.ready();
    return { default: module.SecretsSettings };
  }),
);

/** A secret card in the transcript. */
export function SecretCardItem(props: { item: SecretRequestItem; threadId: string }) {
  return (
    <Suspense fallback={null}>
      <Card {...props} />
    </Suspense>
  );
}

/** Settings → Secrets. */
export function SecretsSettingsPage() {
  return (
    <Suspense fallback={null}>
      <Settings />
    </Suspense>
  );
}
