import { type ComponentProps, lazy, type ReactNode, Suspense } from "react";
import { useTranslation } from "react-i18next";

import { LoadingAnnouncement } from "@/components/ui/skeleton";

/*
 * Screens that pull in a large library load the first time they open, not at
 * startup (ADR-114): the editor (CodeMirror), the terminal (xterm and its
 * WebGL renderer) and Usage. Startup matters most in the phone's WebView,
 * where none of the three is usually opened.
 */

const LazyIdePane = lazy(() =>
  import("@/features/ide/IdePane").then((module) => ({ default: module.IdePane })),
);
const LazyUsagePage = lazy(() =>
  import("@/features/usage/UsagePage").then((module) => ({ default: module.UsagePage })),
);
const LazyTerminalPanel = lazy(() =>
  import("@/features/terminal/TerminalPanel").then((module) => ({
    default: module.TerminalPanel,
  })),
);

/** While a screen's code arrives: an announcement, and the space left empty. */
function Arriving() {
  const { t } = useTranslation("common");
  return <LoadingAnnouncement label={t("loading")} />;
}

function Loaded({ children, quiet = false }: { children: ReactNode; quiet?: boolean }) {
  return <Suspense fallback={quiet ? null : <Arriving />}>{children}</Suspense>;
}

export function IdePane() {
  return (
    <Loaded>
      <LazyIdePane />
    </Loaded>
  );
}

export function UsagePage() {
  return (
    <Loaded>
      <LazyUsagePage />
    </Loaded>
  );
}

/** The terminal mounts hidden until opened, so it arrives without a notice. */
export function TerminalPanel(props: ComponentProps<typeof LazyTerminalPanel>) {
  return (
    <Loaded quiet>
      <LazyTerminalPanel {...props} />
    </Loaded>
  );
}
