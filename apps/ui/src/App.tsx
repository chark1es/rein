import { useEffect } from "react";

import { AppShell } from "@/components/shell/AppShell";
import { startModelWatch } from "@/features/models/modelStore";
import { startDevicePush } from "@/features/notifications/devicePush";
import { startGlance } from "@/features/notifications/glance";
import { startNotifications } from "@/features/notifications/runtime";
import { watchDirectPairLinks } from "@/features/remote/addComputer";
import { startComputerSignIn } from "@/features/remote/computerSignIn";
import { startMachineSync } from "@/features/remote/machineSync";
import { initializeRemote } from "@/features/remote/remoteStore";
import { initializeSubagents } from "@/features/subagents/subagentStore";
import { startThreadGroupSync } from "@/features/threads/groups";
import { startPhoneOta } from "@/features/updates/phoneOtaStore";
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
    // The iPhone's widget and Live Activity (ADR-118); inert elsewhere.
    startGlance();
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
    // A computer that missed a group rename or ungroup catches up (ADR-145).
    startThreadGroupSync();
    // The toaster (a child) is listening by now: say why a link that opened
    // the app could not be used.
    reportLaunchLinkFailures();
    // The shell has rendered: on the phone this confirms a downloaded
    // interface, which is rolled back if a start never gets here (ADR-120).
    void startPhoneOta();
  }, []);

  // A direct pairing link opened while the app runs.
  useEffect(() => watchDirectPairLinks(), []);

  return <AppShell />;
}
