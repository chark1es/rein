import { MessageSquareIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EmptyState } from "@/components/common/EmptyState";
import { Button } from "@/components/ui/button";
import { windowConversation } from "@/lib/platform/conversationWindow";
import { connectedMachines, useApp } from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";
import { showWindowConversation } from "./showConversation";

/**
 * What a conversation window shows while no thread is open in it: its
 * computer is still connecting, or the person left the conversation (Settings
 * or Back can). There is no thread list here to go back to, only
 * the conversation the window was opened for.
 */
export function ConversationWindowAway() {
  const { t } = useTranslation("navigation");
  const connected = useApp((state) => {
    const conversation = windowConversation();
    const machine = conversation === null ? null : splitThreadId(conversation).machine;
    return machine === null || connectedMachines(state).includes(machine);
  });
  return (
    <main className="q-main" aria-label={t("window.awayLabel")}>
      <EmptyState
        fill
        icon={MessageSquareIcon}
        role="status"
        title={connected ? t("window.awayTitle") : t("window.waitingTitle")}
        description={connected ? t("window.awayBody") : t("window.waitingBody")}
        action={
          connected ? (
            <Button type="button" variant="secondary" onClick={() => showWindowConversation()}>
              {t("window.awayAction")}
            </Button>
          ) : undefined
        }
      />
    </main>
  );
}
