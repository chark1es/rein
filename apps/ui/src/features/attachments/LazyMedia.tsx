import type { ComponentProps } from "react";

import { LazyTransientOverlay } from "@/components/shell/lazyDialogs";
import { lazyPane } from "@/components/shell/lazyPanes";

const imageViewer = lazyPane(
  () => import("./ImageViewer").then((module) => module?.ImageViewer),
  ["thread", "common"],
);
const imageAnnotator = lazyPane(
  () => import("./ImageAnnotator").then((module) => module?.ImageAnnotator),
  ["composer", "common"],
);

export function LazyImageViewer(props: ComponentProps<typeof imageViewer.current>) {
  return <LazyTransientOverlay pane={imageViewer} props={props} onClose={props.onClose} />;
}

export function LazyImageAnnotator(props: ComponentProps<typeof imageAnnotator.current>) {
  return <LazyTransientOverlay pane={imageAnnotator} props={props} onClose={props.onClose} />;
}
