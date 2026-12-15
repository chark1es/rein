import { i18n, type Locale } from "@/lib/i18n";
import { applyRebind, type CommandGroup, type CommandId } from "@/lib/keybindings";

/**
 * The command's name in the active language, or in `lng` when given. The
 * command palette also searches the English name (`commandName(id, "en")`),
 * so a shortcut found by its English name keeps working in any language.
 */
export function commandName(id: CommandId, lng?: Locale): string {
  return i18n.t(`commands:names.${id}`, lng ? { lng } : {});
}

/** A command group's heading in the active language. */
export function commandGroupName(group: CommandGroup): string {
  return i18n.t(`commands:groups.${group}`);
}

export type RebindResult = { ok: true } | { ok: false; reason: string };

export function rebind(id: CommandId, binding: string): RebindResult {
  const result = applyRebind(id, binding);
  if (result.ok) return result;
  switch (result.code) {
    case "needsModifier":
      return { ok: false, reason: i18n.t("settings:shortcuts.needsModifier") };
    case "browserReserved":
      return { ok: false, reason: i18n.t("settings:shortcuts.browserReserved") };
    case "windowCapture":
      return { ok: false, reason: i18n.t("settings:shortcuts.windowCapture") };
    case "alreadyUsed":
      return {
        ok: false,
        reason: i18n.t("settings:shortcuts.alreadyUsed", { command: commandName(result.taken) }),
      };
  }
}
