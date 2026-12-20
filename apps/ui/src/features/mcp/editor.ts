/**
 * Pure helpers for the MCP server editor: what changed since it opened, and
 * what to send. The daemon still decides; these only keep a save from sending
 * what the person did not change.
 */
import type { McpTransportInput, McpTransportView } from "@/gen";

/** The daemon's form of a server name: the tool namespace. */
export function normaliseMcpName(name: string): string {
  return name.trim().toLowerCase();
}

/** The parts of a server an editor shows and compares. */
export type McpEditorBase = {
  name: string;
  transport: McpTransportView;
  revision?: string;
};

/** Whether `live` is no longer the server an editor opened as `base`. */
export function mcpServerChanged(base: McpEditorBase, live: McpEditorBase): boolean {
  return (
    live.name !== base.name ||
    JSON.stringify(live.transport) !== JSON.stringify(base.transport) ||
    (live.revision ?? null) !== (base.revision ?? null)
  );
}

function secretInputs(transport: McpTransportInput) {
  return transport.type === "stdio" ? (transport.env ?? []) : (transport.headers ?? []);
}

function sameNames(left: string[], right: string[]): boolean {
  const sorted = (names: string[]) => [...new Set(names)].sort();
  return JSON.stringify(sorted(left)) === JSON.stringify(sorted(right));
}

/**
 * Whether the form's transport differs from the one the editor opened: another
 * kind, command, argument, directory or URL, another set of secret names, or
 * any secret given a new value. A blank value keeps the stored one, so a form
 * left alone sends no transport at all.
 */
export function transportChanged(base: McpTransportView, next: McpTransportInput): boolean {
  if (base.type !== next.type) return true;
  const secrets = secretInputs(next);
  if (secrets.some((secret) => secret.value !== null && secret.value !== undefined)) return true;
  const names = secrets.map((secret) => secret.name);
  if (base.type === "stdio" && next.type === "stdio") {
    return (
      base.command !== next.command ||
      JSON.stringify(base.args) !== JSON.stringify(next.args ?? []) ||
      (base.cwd ?? null) !== (next.cwd ?? null) ||
      !sameNames(base.env_keys, names)
    );
  }
  if (base.type !== "stdio" && next.type !== "stdio") {
    return base.url !== next.url || !sameNames(base.header_keys, names);
  }
  return true;
}
