/**
 * The Preview tab, loaded on first use rather than with the app: first paint
 * shows a thread, and the page preview, its Markdown view and a dev server's
 * page (ADR-158) are not part of it. The fallback keeps the tab's frame so
 * nothing jumps when the panel arrives.
 */

import { type ComponentProps, lazy, Suspense } from "react";
import { cn } from "@/lib/utils";
import type { PreviewPanel as EagerPreviewPanel } from "./PreviewPanel";

const Panel = lazy(() =>
  import("./PreviewPanel").then((module) => ({ default: module.PreviewPanel })),
);

export function PreviewPanel(props: ComponentProps<typeof EagerPreviewPanel>) {
  return (
    <Suspense fallback={<div className={cn("q-pv", `q-pv-${props.variant ?? "panel"}`)} />}>
      <Panel {...props} />
    </Suspense>
  );
}
