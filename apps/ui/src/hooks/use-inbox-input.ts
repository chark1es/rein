import { useMemo } from "react";
import type { InboxInput } from "@/lib/inbox";
import { useApp } from "@/lib/store/appStore";

/**
 * What `inboxForState` reads, selected field by field so the list is rebuilt
 * only when one of them changes, not on every store update (ADR-114).
 */
export function useInboxInput(): InboxInput {
  const threads = useApp((state) => state.threads);
  const dropOverlay = useApp((state) => state.dropOverlay);
  const hosts = useApp((state) => state.hosts);
  const query = useApp((state) => state.ui.query);
  const filter = useApp((state) => state.ui.filter);
  return useMemo(
    () => ({ threads, dropOverlay, hosts, ui: { query, filter } }),
    [threads, dropOverlay, hosts, query, filter],
  );
}
