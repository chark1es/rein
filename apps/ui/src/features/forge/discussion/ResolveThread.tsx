import { CheckIcon, RotateCcwIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { pushToast } from "@/lib/store/appStore";
import { errorText, type PrDiscussion } from "./usePrDiscussion";

/** Resolves an open review thread or opens a resolved one again. */
export function ResolveThread({
  discussion,
  threadId,
}: {
  discussion: PrDiscussion;
  threadId: string;
}) {
  const { t } = useTranslation("pullRequests");
  const [busy, setBusy] = useState(false);
  const open = discussion.tools?.resolvable_threads.includes(threadId) ?? false;
  if (!open && !discussion.tools?.reopenable_threads.includes(threadId)) return null;

  const toggle = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await discussion.write({ type: "resolve_thread", thread_id: threadId, resolved: open });
    } catch (cause) {
      pushToast({
        title: t(open ? "discussion.resolveFailed" : "discussion.reopenFailed"),
        description: errorText(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };
  const Icon = open ? CheckIcon : RotateCcwIcon;
  return (
    <button
      type="button"
      className="q-btn secondary"
      disabled={busy}
      aria-busy={busy || undefined}
      onClick={() => void toggle()}
    >
      <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {t(open ? "discussion.resolve" : "discussion.reopen")}
    </button>
  );
}
