import { lazy, Suspense } from "react";

import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { ensureNamespaces, i18n } from "@/lib/i18n";
import type { ArtifactsTabProps } from "./ArtifactsTab";

// The preview frame and its words load when the tab is first opened.
const ArtifactsTab = lazy(async () => {
  const [module] = await Promise.all([import("./ArtifactsTab"), ensureNamespaces(["preview"])]);
  return { default: module.ArtifactsTab };
});

/** The pull request page's Artifacts tab. */
export function PrArtifacts(props: ArtifactsTabProps) {
  return (
    <Suspense
      fallback={
        <LoadingState label={i18n.t("pullRequests:artifacts.loading")}>
          <Skeleton width="52%" height={10} />
        </LoadingState>
      }
    >
      {/* What one account listed or opened must not stay on screen for another. */}
      <ArtifactsTab key={props.accountId ?? ""} {...props} />
    </Suspense>
  );
}
