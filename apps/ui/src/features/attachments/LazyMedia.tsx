import { type ComponentProps, Suspense } from "react";

import { lazyPane, PaneLoadBoundary } from "@/components/shell/lazyPanes";

const imageViewer = lazyPane(() => import("./ImageViewer").then((module) => module?.ImageViewer));
const imageAnnotator = lazyPane(() =>
  import("./ImageAnnotator").then((module) => module?.ImageAnnotator),
);

export function LazyImageViewer(props: ComponentProps<typeof imageViewer.current>) {
  return (
    <PaneLoadBoundary retry={imageViewer.retry} failed={() => null}>
      {(attempt) => (
        <Suspense key={attempt} fallback={null}>
          <imageViewer.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}

export function LazyImageAnnotator(props: ComponentProps<typeof imageAnnotator.current>) {
  return (
    <PaneLoadBoundary retry={imageAnnotator.retry} failed={() => null}>
      {(attempt) => (
        <Suspense key={attempt} fallback={null}>
          <imageAnnotator.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}
