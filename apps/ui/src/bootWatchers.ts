import { startModelWatch } from "@/features/models/modelStore";
import { startDevicePush } from "@/features/notifications/devicePush";
import { startGlance } from "@/features/notifications/glance";
import { startNotifications } from "@/features/notifications/runtime";
import { startComputerSignIn } from "@/features/remote/computerSignIn";
import { initializeSubagents } from "@/features/subagents/subagentStore";
import { startUsageWatch } from "@/features/usage/usageStore";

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
  startUsageWatch();
  // Harness model lists load as soon as the daemon is online, not when a
  // picker first opens.
  startModelWatch();
  // Signing in on the desktop also makes this computer reachable (ADR-096).
  startComputerSignIn();
  initializeSubagents();
}
