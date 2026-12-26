import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { pushToast } from "@/lib/store/appStore";

export function diffFileId(path: string): string {
  return `pr-file-${path}`;
}

/**
 * Brings one changed file into view. The diff loads in pages, so a file that
 * is not there yet loads the next ones until it is, or there are none left.
 */
export function useDiffJump({
  active,
  page,
  hasMore,
  loading,
  loadMore,
}: {
  /** The Files tab is on screen. */
  active: boolean;
  /** The last page loaded; a load that failed leaves it as it was. */
  page: number;
  hasMore: boolean;
  loading: boolean;
  loadMore: () => Promise<void>;
}) {
  const { t } = useTranslation("pullRequests");
  const [target, setTarget] = useState<string | null>(null);
  const asked = useRef<number | null>(null);

  useEffect(() => {
    if (target === null || !active || loading) return;
    const element = document.getElementById(diffFileId(target));
    if (!element && hasMore && asked.current !== page) {
      asked.current = page;
      void loadMore();
      return;
    }
    asked.current = null;
    setTarget(null);
    if (!element) {
      pushToast({ title: t("guide.fileMissing"), description: target });
      return;
    }
    element.scrollIntoView({ block: "start" });
    element.focus({ preventScroll: true });
  }, [target, active, page, hasMore, loading, loadMore, t]);

  return useCallback((path: string) => {
    asked.current = null;
    setTarget(path);
  }, []);
}
