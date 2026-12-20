import type { AcpAgentSpec, AcpWorkingDir } from "@/gen";
import { i18n } from "@/lib/i18n";

/** The editable shape of the "Add / edit ACP agent" form. */
export type AcpAgentForm = {
  id: string;
  name: string;
  command: string;
  args: string[];
  env: { key: string; value: string }[];
  workingDir: "thread_workspace" | "fixed_path";
  path: string;
};

export const EMPTY_ACP_FORM: AcpAgentForm = {
  id: "",
  name: "",
  command: "",
  // No placeholder row: every row the user adds is a literal argv entry, and
  // an empty one is kept.
  args: [],
  env: [{ key: "", value: "" }],
  workingDir: "thread_workspace",
  path: "",
};

/** A slug we accept as an instance id: lowercase, digits, single dashes. */
export const ACP_ID_PATTERN = /^[a-z0-9](?:[a-z0-9]|-(?=[a-z0-9]))*$/;

/**
 * Validates the form before a request; the daemon validates again.
 *
 * `existingIds` lets the add form refuse an id that is already configured.
 * Editing passes the id being edited as `editingId`.
 */
export function validateAcpAgentForm(
  form: AcpAgentForm,
  options: { existingIds?: string[]; editingId?: string } = {},
): string | null {
  const id = form.id.trim();
  const name = form.name.trim();
  const command = form.command.trim();

  if (!id) return i18n.t("settings:harnesses.validate.idRequired");
  if (!ACP_ID_PATTERN.test(id) || id.includes("--")) {
    return i18n.t("settings:harnesses.validate.idPattern");
  }
  if (id.length > 64) return i18n.t("settings:harnesses.validate.idTooLong");
  if (options.editingId !== undefined && id !== options.editingId) {
    return i18n.t("settings:harnesses.validate.idLocked");
  }
  if (options.editingId === undefined && options.existingIds?.includes(id)) {
    return i18n.t("settings:harnesses.validate.idTaken");
  }
  if (!name) return i18n.t("settings:harnesses.validate.nameRequired");
  // Count characters the way the daemon does (Rust `chars()`), not UTF-16 code
  // units, so an emoji or an accent is one character on both sides.
  if (Array.from(name).length > 80) return i18n.t("settings:harnesses.validate.nameTooLong");
  if (/[\n\r\0]/.test(name)) return i18n.t("settings:harnesses.validate.nameOneLine");
  if (!command) return i18n.t("settings:harnesses.validate.commandRequired");
  if (/[\n\r\0]/.test(command)) return i18n.t("settings:harnesses.validate.commandOneLine");
  if (
    (command.includes("/") || command.includes("\\")) &&
    !isAbsolutePath(command) &&
    !isHomeRelativeCommand(command)
  ) {
    return i18n.t("settings:harnesses.validate.commandPath");
  }

  for (const [index, argument] of form.args.entries()) {
    if (argument.includes("\0"))
      return i18n.t("settings:harnesses.validate.argNul", { row: index + 1 });
  }

  for (const [index, row] of form.env.entries()) {
    if (!row.key.trim() && !row.value) continue;
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(row.key.trim())) {
      return i18n.t("settings:harnesses.validate.envName", { row: index + 1 });
    }
    if (row.value.includes("\0")) {
      return i18n.t("settings:harnesses.validate.envNul", { row: index + 1 });
    }
  }

  if (form.workingDir === "fixed_path") {
    const path = form.path.trim();
    if (!path) return i18n.t("settings:harnesses.validate.pathRequired");
    if (!isAbsolutePath(path)) return i18n.t("settings:harnesses.validate.pathAbsolute");
  }

  return null;
}

function isAbsolutePath(path: string): boolean {
  // Either platform's form: the daemon is authoritative and its platform can
  // differ from this browser's (a desktop app talking to a remote host, or a
  // phone paired to a Windows machine). Rejecting a path the daemon would
  // accept because this device is not that platform is wrong; a path the
  // daemon refuses comes back as a validation error from it.
  return (
    path.startsWith("/") ||
    // `C:\dir` or `C:/dir`.
    /^[A-Za-z]:[\\/]/.test(path) ||
    // A UNC share `\\server\share`.
    /^\\\\[^\\]/.test(path)
  );
}

/**
 * A command written from the home folder: `~/bin/agent`, or `~\\bin\\agent`
 * for a Windows host. The daemon expands it when the agent starts. Either
 * form is accepted here for the same reason as {@link isAbsolutePath}: the
 * host's platform decides, and the daemon refuses `~\\` on Unix. `~user/` and
 * a bare `~` are not home paths. Only the command gets this; a fixed working
 * directory stays absolute.
 */
export function isHomeRelativeCommand(command: string): boolean {
  return /^~[\\/]./.test(command);
}

/** Exported for tests: both absolute forms are accepted, on any device. */
export function isPlatformAbsolutePath(path: string): boolean {
  return isAbsolutePath(path);
}

/** Converts the form to the daemon's configuration shape. */
export function acpAgentSpecFromForm(form: AcpAgentForm): AcpAgentSpec {
  const working_dir: AcpWorkingDir =
    form.workingDir === "fixed_path"
      ? { kind: "fixed_path", path: form.path.trim() }
      : { kind: "thread_workspace" };
  return {
    id: form.id.trim(),
    name: form.name.trim(),
    command: form.command.trim(),
    // Every row is literal argv, including one the user left empty on purpose.
    args: [...form.args],
    env: Object.fromEntries(
      form.env.filter((row) => row.key.trim().length > 0).map((row) => [row.key.trim(), row.value]),
    ),
    working_dir,
  };
}

/** Fills the form from a configured agent, for editing. */
export function formFromAcpAgent(agent: {
  id: string;
  name: string;
  command: string;
  args: string[];
  env: Record<string, string | undefined>;
  working_dir: AcpWorkingDir;
}): AcpAgentForm {
  return {
    id: agent.id,
    name: agent.name,
    command: agent.command,
    args: [...agent.args],
    env:
      Object.keys(agent.env).length > 0
        ? Object.entries(agent.env).map(([key, value]) => ({ key, value: value ?? "" }))
        : [{ key: "", value: "" }],
    workingDir: agent.working_dir.kind,
    path: agent.working_dir.kind === "fixed_path" ? agent.working_dir.path : "",
  };
}

/**
 * The new-thread harness picker: built-ins first, then configured agents.
 *
 * A configured agent that is missing its executable stays listed, disabled
 * and marked not installed, so the person sees why it cannot be chosen
 * rather than an agent that silently vanished.
 */
export function acpPickerOptions(
  builtins: { value: string; label: string }[],
  agents: { id: string; name: string; installed: boolean }[],
): { value: string; label: string; disabled?: boolean }[] {
  return [
    ...builtins,
    ...agents.map((agent) =>
      agent.installed
        ? { value: `acp:${agent.id}`, label: agent.name }
        : {
            value: `acp:${agent.id}`,
            label: i18n.t("settings:harnesses.acp.notInstalledOption", { name: agent.name }),
            // Shown so the person sees why it is missing, but never chosen.
            disabled: true,
          },
    ),
  ];
}

/**
 * The mode ids the new-thread picker reads, with the same probe/cache fallback
 * as the model list.
 */
export function acpModeChoices(
  probe: { modes: { id: string }[] } | undefined,
  probeFailed: boolean,
  cached: { id: string }[] | undefined,
): string[] {
  if (probe && !probeFailed) return probe.modes.map((mode) => mode.id);
  return (cached ?? []).map((mode) => mode.id);
}

/**
 * The thinking levels the new-thread picker reads for a configured agent, with
 * the same probe/cache fallback as the model list.
 */
export function acpEffortChoices(
  probe: { efforts?: string[] } | undefined,
  probeFailed: boolean,
  cached: string[] | undefined,
): string[] {
  const levels = probe && !probeFailed ? (probe.efforts ?? []) : (cached ?? []);
  return levels.map((level) => level.trim()).filter((level) => level !== "");
}

/**
 * The model ids the new-thread picker offers for a configured agent.
 *
 * A probe that ran successfully is the fresh answer. A failed probe (a rejected
 * request, an answer that carries `error`, or a device that may not probe at
 * all) falls back to the last successful result the daemon stored in the list,
 * so the picker is never emptied by a failure that says nothing about the
 * models the agent advertises.
 */
export function acpModelChoices(
  probe: { models: { id: string }[] } | undefined,
  probeFailed: boolean,
  cached: { id: string }[] | undefined,
): string[] {
  if (probe && !probeFailed) return probe.models.map((model) => model.id);
  return (cached ?? []).map((model) => model.id);
}
