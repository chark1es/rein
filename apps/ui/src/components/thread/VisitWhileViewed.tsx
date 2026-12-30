import { useEffect } from "react";

import { useApp, visitThread } from "@/lib/store/appStore";
import { useWindowViewed } from "@/lib/use-window-viewed";

/**
 * Records a visit to an open thread that reads unread, only while its window
 * is shown and focused (`useWindowViewed`), and catches up the moment it is.
 * A turn that ends in a hidden window stays unread on every device until the
 * person comes back to it. One read while its computer is out of reach is
 * recorded once the connection is back (ADR-297). Its own component, so a window gaining or losing
 * focus re-renders this and not the pane around it.
 */
export function VisitWhileViewed({ threadId, unread }: { threadId: string; unread: boolean }) {
  const viewed = useWindowViewed();
  const online = useApp((state) => state.connection.status === "online");
  useEffect(() => {
    if (unread && viewed && online) visitThread(threadId);
  }, [threadId, unread, viewed, online]);
  return null;
}
