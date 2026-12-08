import { useEffect } from "react";

import { attachedToLocalDaemon } from "@/features/remote/computerSignIn";
import { navigate, useApp } from "@/lib/store/appStore";
import { markWelcomeSeen, shouldOpenWelcome, WELCOME_ROUTE, welcomeSeen } from "./welcome";

/** Opens the Welcome page once on a fresh desktop install (ADR-116). */
export function useFirstRunWelcome(): void {
  const synced = useApp((state) => state.lastSyncAt !== null);
  const loadingThreads = useApp((state) => state.loadingThreads);
  const threadCount = useApp((state) => Object.keys(state.threads).length);
  const onInbox = useApp((state) => state.ui.route.kind === "inbox");

  useEffect(() => {
    const open = shouldOpenWelcome({
      attachedLocally: attachedToLocalDaemon(),
      seen: welcomeSeen(),
      synced,
      loadingThreads,
      threadCount,
      onInbox,
    });
    if (!open) return;
    markWelcomeSeen();
    navigate(WELCOME_ROUTE);
  }, [synced, loadingThreads, threadCount, onInbox]);
}
