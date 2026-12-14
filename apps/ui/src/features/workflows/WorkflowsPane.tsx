import { Suspense } from "react";
import { useTranslation } from "react-i18next";

import { FormArriving, LoadFailed, lazyPane, PaneLoadBoundary } from "@/components/shell/lazyPanes";
import { ensureNamespace } from "@/lib/i18n";

/**
 * The Workflows page and its strings load together, the first time it opens
 * (ADR-152), so neither costs the startup bundle anything.
 */
const page = lazyPane<{ path?: string }>(() =>
  Promise.all([import("./WorkflowsPage"), ensureNamespace("workflows")]).then(
    ([module]) => module?.WorkflowsPage,
  ),
);

export function WorkflowsPane({ path }: { path: string }) {
  const { t } = useTranslation("settings");
  const frame = (body: React.ReactNode) => (
    <main className="q-main" aria-label={t("nav.workflows")}>
      {body}
    </main>
  );
  return (
    <PaneLoadBoundary
      retry={page.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense
          key={attempt}
          fallback={frame(
            <div className="q-page">
              <FormArriving />
            </div>,
          )}
        >
          <page.current path={path} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}
