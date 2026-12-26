import { MessageSquareIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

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
      <div className="q-center-empty">
        <div className="q-empty w-fit max-w-115" style={{ padding: 0 }}>
          <MessageSquareIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
          <h3 style={{ fontSize: 16, lineHeight: "24px" }}>
            {connected ? t("window.awayTitle") : t("window.waitingTitle")}
          </h3>
          <p className="m-0" role="status">
            {connected ? t("window.awayBody") : t("window.waitingBody")}
          </p>
          {connected ? (
            <Button type="button" variant="secondary" onClick={() => showWindowConversation()}>
              {t("window.awayAction")}
            </Button>
          ) : null}
        </div>
      </div>
    </main>
  );
}
