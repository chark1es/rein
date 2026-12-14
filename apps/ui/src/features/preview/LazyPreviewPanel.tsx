/**
 * The Preview tab, loaded on first use rather than with the app: first paint
 * shows a thread, and the page preview, its Markdown view and a dev server's
 * page (ADR-158) are not part of it. The fallback keeps the tab's frame so
 * nothing jumps when the panel arrives.
 *
 * It loads through `lazyPane` like the other screens loaded on first use
 * (ADR-114): code that did not arrive (a window kept open across a deploy, a
 * flaky network) shows Retry inside the tab instead of unmounting the app.
 */

import { type ComponentProps, type ReactNode, Suspense } from "react";
import { LoadFailed, lazyPane, PaneLoadBoundary } from "@/components/shell/lazyPanes";
import { cn } from "@/lib/utils";
import type { PreviewPanel as EagerPreviewPanel } from "./PreviewPanel";

type Props = ComponentProps<typeof EagerPreviewPanel>;

const panel = lazyPane<Props>(() =>
  import("./PreviewPanel").then((module) => module?.PreviewPanel),
);

export function PreviewPanel(props: Props) {
  const frame = (body?: ReactNode) => (
    <div className={cn("q-pv", `q-pv-${props.variant ?? "panel"}`)}>{body}</div>
  );
  return (
    <PaneLoadBoundary
      retry={panel.retry}
      failed={(retry, retrying) => frame(<LoadFailed retry={retry} retrying={retrying} />)}
    >
      {(attempt) => (
        <Suspense key={attempt} fallback={frame()}>
          <panel.current {...props} />
        </Suspense>
      )}
    </PaneLoadBoundary>
  );
}
