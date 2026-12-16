import type {
  HarnessKind,
  McpCaller,
  McpConflictResolution,
  McpServerView,
  McpTransportView,
} from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { i18n } from "@/lib/i18n";

/**
 * How each adapter receives the hub entry (docs/mcp.md).
 *
 * This is a property of the adapter, not of one server, so it is presented
 * here rather than shipped over the wire.
 */
export function deliveryLabel(harness: HarnessKind): string {
  return i18n.t(`library:mcp.delivery.${harness}`);
}

export function transportKind(transport: McpTransportView): string {
  return transport.type === "stdio" ? "stdio" : transport.type === "http" ? "HTTP" : "SSE";
}

export function transportSummary(transport: McpTransportView): string {
  if (transport.type === "stdio") {
    return [transport.command, ...transport.args].join(" ");
  }
  return transport.url;
}

export function secretNames(transport: McpTransportView): string[] {
  return transport.type === "stdio" ? transport.env_keys : transport.header_keys;
}

export { MCP_HARNESSES, type ServerStatusKind, serverStatus } from "./status";

export function harnessName(harness: HarnessKind): string {
  return HARNESS_LABELS[harness];
}

/** A conflict is reported by the daemon as a redacted error string. */
export function conflictText(server: McpServerView): string | null {
  const error = server.last_error;
  if (!error) return null;
  if (/already has a server named|name conflict/i.test(error)) return error;
  return null;
}

export function isRemote(server: McpServerView): boolean {
  return Boolean(server.runs_on);
}

export function machineEnabled(server: McpServerView, machine: string | null): boolean {
  return server.enabled.by_machine.find((entry) => entry.machine === machine)?.enabled ?? true;
}

export function enabledFor(
  server: McpServerView,
  harness: HarnessKind,
  machine: string | null,
): boolean {
  const byHarness = server.enabled.by_harness.find((entry) => entry.harness === harness);
  const harnessOn = byHarness?.enabled ?? true;
  return harnessOn && machineEnabled(server, machine);
}

/** Who asked for a tool call, in words rather than protocol variants. */
export function callerLabel(caller: McpCaller): string {
  switch (caller.kind) {
    case "harness":
      return caller.thread_id
        ? i18n.t("library:mcp.caller.harnessThread", {
            harness: harnessName(caller.harness),
            thread: caller.thread_id,
          })
        : harnessName(caller.harness);
    case "client":
      return i18n.t("library:mcp.caller.device");
    case "remote":
      return caller.machine
        ? i18n.t("library:mcp.caller.remoteFrom", { machine: caller.machine })
        : i18n.t("library:mcp.caller.remote");
  }
}

/** The four ways to settle a name conflict, in the order the popover lists them. */
export const CONFLICT_CHOICES = [
  { value: "keep_mine" },
  { value: "use_theirs" },
  { value: "rename" },
  { value: "skip" },
] as const;

export type ConflictChoice = (typeof CONFLICT_CHOICES)[number]["value"];

/**
 * The typed resolution for a choice, or `null` when it cannot be sent yet
 * (a rename with no name). The daemon validates the name itself.
 */
export function conflictResolution(
  choice: ConflictChoice,
  rename: string,
): McpConflictResolution | null {
  switch (choice) {
    case "keep_mine":
      return { action: "keep_mine" };
    case "use_theirs":
      return { action: "use_theirs" };
    case "skip":
      return { action: "skip" };
    case "rename": {
      const name = rename.trim();
      return name ? { action: "rename", name } : null;
    }
  }
}
