import type { HarnessKind, McpServerStatusKind, McpServerView } from "@/gen";
import { i18n } from "@/lib/i18n";

/** Every harness the hub can deliver a server to. */
export const MCP_HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

/** The daemon reports missing credentials as a redacted start or call error. */
function needsCredential(server: McpServerView): boolean {
  return Boolean(
    server.last_error &&
      /credential|token|api[ _-]?key|unauthori[sz]ed|not set|not configured|missing/i.test(
        server.last_error,
      ),
  );
}

/** What a server's health is, as a kind the Sidebar and the page both word. */
export type ServerStatusKind =
  | "unreachable"
  | "sharedFrom"
  | "needsCredential"
  | "signIn"
  | McpServerStatusKind;

export function serverStatus(
  server: McpServerView,
  ownerName?: string,
): {
  kind: ServerStatusKind;
  label: string;
  tone: "ok" | "warn" | "danger" | "off";
} {
  const status = (kind: ServerStatusKind, tone: "ok" | "warn" | "danger" | "off") => ({
    kind,
    tone,
    // A state a newer daemon adds has no words yet; it is shown as sent.
    label: i18n.t(`sidebar:mcpStatus.${kind}`, { host: ownerName, defaultValue: kind }),
  });
  if (server.runs_on) {
    return server.status === "error"
      ? status("unreachable", "danger")
      : status(ownerName ? "sharedFrom" : "remote", "off");
  }
  if (server.sign_in === "needed") return status("signIn", "warn");
  if (needsCredential(server)) return status("needsCredential", "warn");
  switch (server.status) {
    case "ready":
      return status("ready", "ok");
    case "starting":
      return status("starting", "warn");
    case "error":
      return status("error", "danger");
    case "waiting":
      return status("waiting", "warn");
    default:
      return status(server.status, "off");
  }
}
