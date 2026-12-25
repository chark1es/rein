import { startModelWatch } from "@/features/models/modelStore";
import { startDevicePush } from "@/features/notifications/devicePush";
import { startGlance } from "@/features/notifications/glance";
import { startNotifications } from "@/features/notifications/runtime";
import { startComputerSignIn } from "@/features/remote/computerSignIn";
import { startShareInbox } from "@/features/share/listener";
import { initializeSubagents } from "@/features/subagents/subagentStore";
import { startThreadGroupSync } from "@/features/threads/groups";
import { startUsageWatch } from "@/features/usage/usageStore";
import { startDaemonStateNotice } from "@/lib/platform/daemonState";

/**
 * Post-first-paint background watchers started by `App`. Loaded as one chunk
 * right after the shell mounts so notification/push/usage/model/subagent code
 * never blocks first paint.
 */
export function startBootWatchers(): void {
  startNotifications();
  startDevicePush();
  // The iPhone's widget and Live Activity (ADR-118); inert elsewhere.
  startGlance();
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
  // The desktop shell says when this computer's daemon cannot start (ADR-220).
  startDaemonStateNotice();
}
