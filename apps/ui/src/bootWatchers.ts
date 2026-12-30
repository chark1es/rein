import { startAgentAppearance } from "@/features/appearance/agentAppearance";
import { startDevicePanelWatch } from "@/features/devices/devicesStore";
import { startHomeWidgets } from "@/features/homeWidgets/native";
import { startModelWatch } from "@/features/models/modelStore";
import { startDevicePush } from "@/features/notifications/devicePush";
import { startGlance } from "@/features/notifications/glance";
import { startNotifications } from "@/features/notifications/runtime";
import { startComputerSignIn } from "@/features/remote/computerSignIn";
import { startShareInbox } from "@/features/share/listener";
import { initializeSubagents } from "@/features/subagents/subagentStore";
import { startThreadGroupSync } from "@/features/threads/groups";
import { startUsageWatch } from "@/features/usage/usageStore";
import { oldEntries } from "@/lib/keptHost";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { startDaemonStateNotice } from "@/lib/platform/daemonState";
import { startKeptComputers } from "@/lib/store/keptComputers";

/**
 * Post-first-paint background watchers started by `App`. Loaded as one chunk
 * right after the shell mounts so notification/push/usage/model/subagent code
 * never blocks first paint.
 */
export function startBootWatchers(): void {
  // A window that shows one conversation only reads what its own view needs.
  // Everything the app does once (notifications, groups, signing in, answering
  // agents) stays with the main window, or it would happen in each.
  if (isConversationWindow()) {
    startUsageWatch();
    startModelWatch();
    initializeSubagents();
    return;
  }
  startNotifications();
  startDevicePush();
  // The iPhone's widget and Live Activity (ADR-118); inert elsewhere.
  startGlance();
  // The widgets agents keep for the phone's home screen (ADR-276).
  startHomeWidgets();
  // What other Android apps share into rein (ADR-270); inert elsewhere.
  startShareInbox();
  startUsageWatch();
  // Harness model lists load as soon as the daemon is online, not when a
  // picker first opens.
  startModelWatch();
  // Signing in on the desktop also makes this computer reachable (ADR-096).
  startComputerSignIn();
  initializeSubagents();
  // A computer that missed a group rename or ungroup catches up (ADR-145).
  startThreadGroupSync();
  // A computer without unsent words is forgotten after a month (ADR-323).
  startKeptComputers();
  // Words an older build kept by a host's name alone.
  if (oldEntries().length > 0) {
    void import("@/lib/oldHosts").then(
      ({ start }) => start(),
      () => undefined,
    );
  }
  // Agents that may change how rein looks ask this app.
  startAgentAppearance();
  // An agent that opens a device shows it in its thread's Device tab (ADR-153).
  startDevicePanelWatch();
  // The desktop shell says when this computer's daemon cannot start (ADR-220).
  startDaemonStateNotice();
}
