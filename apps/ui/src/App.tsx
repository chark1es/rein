import { useEffect } from "react";

import { loadBootWatchers } from "@/bootWatchersLoader";
import { AppShell } from "@/components/shell/AppShell";
import { AppErrorBoundary } from "@/components/shell/ErrorBoundaries";
import { preloadPanes } from "@/components/shell/lazyPanes";
import { startConversationWindow } from "@/features/conversationWindow/showConversation";
import { startLocalComputerMachineWatch } from "@/features/remote/localDaemon";
import { startMachineSync } from "@/features/remote/machineSync";
import { initializeRemote } from "@/features/remote/remoteStore";
import { startPhoneOta } from "@/features/updates/phoneOtaStore";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { reportLaunchLinkFailures } from "@/lib/platform/mobile";
import { waitForQuietRender } from "@/lib/renderHealth";
import { startConnection } from "@/lib/store/appStore";

export { loadBootWatchers };

/**
 * When the phone may confirm a downloaded interface (ADR-120): the core
 * thread chunk has evaluated, and the shell has then run for a few seconds
 * without an error boundary catching anything. A bundle that draws its first
 * frame and then fails as data arrives stays on probation, so the next launch
 * goes back to the interface that worked.
 */
export function phoneOtaReady(): Promise<void> {
  return preloadPanes.thread().then(() => waitForQuietRender());
}

export function App() {
  useKeyboardShortcuts();

  useEffect(() => {
    // Register the desktop local-daemon identity listener before the first
    // handshake so refresh requests always carry `host_machine_id` (ADR-100).
    startLocalComputerMachineWatch();
    startConnection();
    initializeRemote();
    // Every enabled computer on the account stays connected (ADR-115).
    startMachineSync();
    // A window opened for one conversation shows it once its computer is here.
    const stopConversationWindow = startConversationWindow();
    // The toaster (a child) is listening by now: say why a link that opened
    // the app could not be used.
    reportLaunchLinkFailures();
    // On the phone, confirm a downloaded OTA interface only once the shell
    // has rendered, the core thread chunk has evaluated and nothing failed to
    // draw for a few seconds (ADR-120).
    void startPhoneOta(undefined, phoneOtaReady);
    // Start non-visual background watchers right after first paint, retrying
    // if the chunk fetch fails transiently.
    const stopBootWatchers = loadBootWatchers();
    return () => {
      stopConversationWindow();
      stopBootWatchers();
    };
  }, []);

  // A render error no region caught shows a way back, not a blank window.
  return (
    <AppErrorBoundary>
      <AppShell />
    </AppErrorBoundary>
  );
}
