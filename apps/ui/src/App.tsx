import { useEffect } from "react";

import { AppShell } from "@/components/shell/AppShell";
import { startModelWatch } from "@/features/models/modelStore";
import { startDevicePush } from "@/features/notifications/devicePush";
import { startNotifications } from "@/features/notifications/runtime";
import { watchDirectPairLinks } from "@/features/remote/addComputer";
import { startComputerSignIn } from "@/features/remote/computerSignIn";
import { startMachineSync } from "@/features/remote/machineSync";
import { initializeRemote } from "@/features/remote/remoteStore";
import { initializeSubagents } from "@/features/subagents/subagentStore";
import { startUsageWatch } from "@/features/usage/usageStore";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { reportLaunchLinkFailures } from "@/lib/platform/mobile";
import { startConnection } from "@/lib/store/appStore";

export function App() {
  useKeyboardShortcuts();

  useEffect(() => {
    startConnection();
    startNotifications();
    startDevicePush();
    startUsageWatch();
    // Harness model lists load as soon as the daemon is online, not when a
    // picker first opens.
    startModelWatch();
    initializeRemote();
    // Every enabled computer on the account stays connected (ADR-115).
    startMachineSync();
    // Signing in on the desktop also makes this computer reachable (ADR-096).
    startComputerSignIn();
    initializeSubagents();
    // The toaster (a child) is listening by now: say why a link that opened
    // the app could not be used.
    reportLaunchLinkFailures();
  }, []);

  // A direct pairing link opened while the app runs.
  useEffect(() => watchDirectPairLinks(), []);

  return <AppShell />;
}
