import { lazy, Suspense } from "react";

import { useQuitQuestion } from "@/lib/platform/desktopShell";
import { RegionBoundary } from "./ErrorBoundaries";

const QuitDialog = lazy(() =>
  import("./QuitDialog").then((module) => ({ default: module.QuitDialog })),
);

/**
 * The desktop shell's question before a quit that would stop agents, above
 * either layout. The dialog loads when it is first asked; one that cannot
 * load says nothing, and the shell then quits.
 */
export function QuitQuestion() {
  const { turns, answer } = useQuitQuestion();
  if (turns === null) return null;
  return (
    <RegionBoundary region="quit-question" resetKey={turns} fallback="hidden">
      <Suspense fallback={null}>
        <QuitDialog turns={turns} answer={answer} />
      </Suspense>
    </RegionBoundary>
  );
}
