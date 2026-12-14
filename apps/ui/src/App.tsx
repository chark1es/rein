import { useEffect } from "react";

import { loadBootWatchers } from "@/bootWatchersLoader";
import { AppShell } from "@/components/shell/AppShell";
import { preloadPanes } from "@/components/shell/lazyPanes";
import { watchDirectPairLinks } from "@/features/remote/addComputer";
import { startLocalComputerMachineWatch } from "@/features/remote/localDaemon";
import { startMachineSync } from "@/features/remote/machineSync";
import { initializeRemote } from "@/features/remote/remoteStore";
import { startPhoneOta } from "@/features/updates/phoneOtaStore";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { reportLaunchLinkFailures } from "@/lib/platform/mobile";
import { startConnection } from "@/lib/store/appStore";

export { loadBootWatchers };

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
    // The toaster (a child) is listening by now: say why a link that opened
    // the app could not be used.
    reportLaunchLinkFailures();
    // On the phone, confirm a downloaded OTA interface only once both the
    // shell has rendered and the core thread chunk has evaluated (ADR-120).
    void startPhoneOta(undefined, () => preloadPanes.thread());
    // Start non-visual background watchers right after first paint, retrying
    // if the chunk fetch fails transiently.
    return loadBootWatchers();
  }, []);

  // A direct pairing link opened while the app runs.
  useEffect(() => watchDirectPairLinks(), []);

  return <AppShell />;
}
