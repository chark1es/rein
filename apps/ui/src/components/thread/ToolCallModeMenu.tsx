import { ListFilterIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  MenuGroup,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
} from "@/components/ui/menu";
import { useIsPhone } from "@/hooks/use-media-query";
import {
  isToolCallMode,
  setThreadToolCallMode,
  TOOL_CALL_MODES,
  toolCallModeKey,
  useThreadToolCallOverride,
  useToolCallMode,
} from "@/lib/toolCallMode";

/** "device" follows Settings → Chat; a mode is this thread's own choice. */
type Choice = "device" | (typeof TOOL_CALL_MODES)[number];

/**
 * The thread header's quick switch for how much of the agent's work this
 * thread shows on this device. "Use the device setting" clears the thread's
 * own choice, so it follows Settings → Chat again.
 */
export function ToolCallModeMenu({ threadId }: { threadId: string }) {
  const { t } = useTranslation("thread");
  const device = useToolCallMode();
  const override = useThreadToolCallOverride(threadId);
  const inline = useIsPhone();
  const items = (
    <MenuRadioGroup
      value={override ?? "device"}
      onValueChange={(value: Choice) => {
        setThreadToolCallMode(threadId, isToolCallMode(value) ? value : null);
      }}
    >
      <MenuRadioItem value="device" closeOnSelect>
        {t("toolCallModes.followDevice", {
          mode: t(`toolCallModes.${toolCallModeKey(device)}`),
        })}
      </MenuRadioItem>
      {TOOL_CALL_MODES.map((mode) => (
        <MenuRadioItem key={mode} value={mode} closeOnSelect>
          {t(`toolCallModes.${toolCallModeKey(mode)}`)}
        </MenuRadioItem>
      ))}
    </MenuRadioGroup>
  );
  // A phone has no room for a submenu beside the menu (as ThreadMenuItems).
  if (inline) {
    return (
      <>
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>{t("toolCallModes.label")}</MenuGroupLabel>
          {items}
        </MenuGroup>
      </>
    );
  }
  return (
    <MenuSub>
      <MenuSubTrigger icon={<ListFilterIcon />}>{t("toolCallModes.label")}</MenuSubTrigger>
      <MenuSubContent className="min-w-56">{items}</MenuSubContent>
    </MenuSub>
  );
}
