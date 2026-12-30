import { isDemoMode } from "@/features/demo/demoMode";
import { readBootConfig } from "@/lib/client/config";
import { addBusyCheck } from "@/lib/platform/otaSafeApply";
import { secretShell } from "@/lib/platform/secrets";

/**
 * Has the browser ask before the page is closed or reloaded, for as long as
 * `wouldLose` says so at that moment (ADR-309).
 *
 * The answer arms it while there is anything to ask about, so a page without
 * unsaved work has no such listener and stays eligible for the browser's
 * back/forward cache. Only a browser tab has this question: the apps show none.
 *
 * In every shell the same answer holds back a reload that nobody asked for: the
 * field the words were typed in can be gone from the page by then.
 */
export function leaveGuard(wouldLose: () => boolean): (armed: boolean) => void {
  let armed = false;
  let isWanted = false;
  // The demo's files are not the person's.
  const loses = () => !isDemoMode() && !readBootConfig().mock && wouldLose();
  addBusyCheck(() => isWanted && loses());
  const ask = (event: BeforeUnloadEvent) => {
    if (!loses()) return;
    event.preventDefault();
    // Browsers from before 2023 ask only for this.
    event.returnValue = true;
  };
  return (next) => {
    isWanted = next;
    if (next === armed || typeof window === "undefined" || secretShell() !== "web") return;
    armed = next;
    if (armed) window.addEventListener("beforeunload", ask);
    else window.removeEventListener("beforeunload", ask);
  };
}
