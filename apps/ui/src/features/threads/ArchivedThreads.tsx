import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useInboxInput, useRowMachine } from "@/hooks/use-inbox-input";
import { absoluteDateTime } from "@/lib/format";
import { isArchived } from "@/lib/inbox";
import { anyThreadArchive, openThread, unarchiveThread, useApp } from "@/lib/store/appStore";

/** Threads listed at first, and how many more each press adds. */
const PAGE = 25;

/**
 * Settings → Threads → Archived threads (ADR-250): every connected computer's
 * archived threads, newest first, each with Restore. Its title opens it.
 */
export function ArchivedThreads() {
  const { t } = useTranslation(["settings", "sidebar"]);
  const { threads } = useInboxInput();
  const machineOf = useRowMachine();
  const [shown, setShown] = useState(PAGE);
  const [restoring, setRestoring] = useState<ReadonlySet<string>>(new Set());
  const archived = useMemo(
    () =>
      Object.values(threads)
        .filter(isArchived)
        .sort((a, b) => Date.parse(b.archived_at ?? "") - Date.parse(a.archived_at ?? "")),
    [threads],
  );
  const supported = useApp(anyThreadArchive);
  if (!supported && archived.length === 0) return null;

  const restore = async (id: string) => {
    setRestoring((ids) => new Set(ids).add(id));
    await unarchiveThread(id);
    setRestoring((ids) => new Set([...ids].filter((other) => other !== id)));
  };
  return (
    <div className="q-group">
      <h2>{t("threads.archived.title")}</h2>
      <p className="q-field-note">
        {t(archived.length === 0 ? "threads.archived.empty" : "threads.archived.lead")}
      </p>
      {archived.slice(0, shown).map((thread) => {
        const id = thread.thread_id;
        const title = thread.title.trim() || t("sidebar:untitledThread");
        const where = [
          machineOf(thread)?.name,
          thread.project_path ?? thread.workspace_path,
          thread.archived_at ? absoluteDateTime(thread.archived_at) : null,
        ];
        return (
          <div className="q-field" key={id}>
            <div className="lab">
              <button type="button" className="q-link t" onClick={() => openThread(id)}>
                {title}
              </button>
              <div className="s">{where.filter(Boolean).join(" · ")}</div>
            </div>
            <div className="ctl">
              <button
                type="button"
                className="q-btn secondary"
                aria-label={t("threads.archived.restoreNamed", { title })}
                disabled={restoring.has(id)}
                onClick={() => void restore(id)}
              >
                {t("threads.archived.restore")}
              </button>
            </div>
          </div>
        );
      })}
      {archived.length > shown ? (
        <button
          type="button"
          className="q-btn secondary"
          onClick={() => setShown((count) => count + PAGE)}
        >
          {t("threads.archived.more", { count: Math.min(PAGE, archived.length - shown) })}
        </button>
      ) : null}
    </div>
  );
}
