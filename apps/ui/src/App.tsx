import { useEffect } from "react";

import { AppShell } from "@/components/shell/AppShell";
import { watchDirectPairLinks } from "@/features/remote/addComputer";
import { startMachineSync } from "@/features/remote/machineSync";
import { initializeRemote } from "@/features/remote/remoteStore";
import { startPhoneOta } from "@/features/updates/phoneOtaStore";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { reportLaunchLinkFailures } from "@/lib/platform/mobile";
import { startConnection } from "@/lib/store/appStore";

export function App() {
  useKeyboardShortcuts();

  useEffect(() => {
    startConnection();
    initializeRemote();
    // Every enabled computer on the account stays connected (ADR-115).
    startMachineSync();
    // The toaster (a child) is listening by now: say why a link that opened
    // the app could not be used.
    reportLaunchLinkFailures();
    // The shell has rendered: on the phone this confirms a downloaded
    // interface, which is rolled back if a start never gets here (ADR-120).
    void startPhoneOta();
    // Start non-visual background watchers right after first paint.
    void import("./bootWatchers").then(({ startBootWatchers }) => startBootWatchers());
  }, []);

  // A direct pairing link opened while the app runs.
  useEffect(() => watchDirectPairLinks(), []);

  return <AppShell />;
}
