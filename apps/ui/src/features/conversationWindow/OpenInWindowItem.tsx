import { AppWindowIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";

import { MenuItem } from "@/components/ui/menu";
import {
  canOpenConversationWindow,
  isConversationWindow,
  nameConversationWindow,
  openConversationWindow,
} from "@/lib/platform/conversationWindow";
import { getState, pushToast } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";

/**
 * **Open in new window** in the thread header's menu. The desktop app only,
 * and not inside a conversation window, which already is one.
 */
export function OpenInWindowItem({ threadId, title }: { threadId: string; title: string }) {
  const { t } = useTranslation("navigation");
  if (!canOpenConversationWindow() || isConversationWindow()) return null;
  return (
    <MenuItem
      icon={<AppWindowIcon />}
      onSelect={() => {
        void openConversationWindow(stableThreadId(threadId, getState().focus), title).catch(() =>
          pushToast({
            variant: "error",
            title: t("window.openFailed"),
            description: t("window.openFailedBody"),
          }),
        );
      }}
    >
      {t("window.open")}
    </MenuItem>
  );
}

/** Keeps a conversation window's title on the thread it shows. */
export function useConversationWindowTitle(title: string): void {
  useEffect(() => nameConversationWindow(title), [title]);
}
