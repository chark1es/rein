import "@/styles/memory.css";
import { BookMarkedIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Switch } from "@/components/ui/switch";
import type { Memory, MemoryInjection } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { markNotRelevant, setThreadMemoryDisabled } from "./changes";
import { reasonLabel } from "./labels";
import { openMemory } from "./routes";
import { loadThreadMemory, useMemory, useMemoryCanWrite, useMemoryOn } from "./store";

/**
 * The thread's quiet memory indicator under the composer: how many memories
 * the current harness session received, and a popover that says which, why
 * and at what cost, what this thread saved, and a switch to turn memory off
 * for this thread. Rendered only while memory is on.
 */
export function ThreadMemory({ threadId }: { threadId: string }) {
  const on = useMemoryOn();
  if (!on) return null;
  return <Indicator threadId={threadId} />;
}

function Indicator({ threadId }: { threadId: string }) {
  const { t } = useTranslation("memory");
  const view = useMemory((state) => state.threads[threadId] ?? null);

  useEffect(() => {
    void loadThreadMemory(threadId);
  }, [threadId]);

  const count = view ? new Set(delivered(view.injections).map((entry) => entry.memory_id)).size : 0;
  const label = !view
    ? t("thread.label")
    : view.disabled
      ? t("thread.off")
      : t("thread.count", { count });
  return (
    <Popover>
      <PopoverTrigger className={cn("q-mem-ind", view?.disabled && "off")} aria-label={label}>
        <BookMarkedIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <SwapLabel
          className="lbl"
          labels={[t("thread.short"), t("thread.offShort")]}
          on={view?.disabled === true}
        />
        {view && !view.disabled && count > 0 ? (
          <span className="q-num ct">{formatNumber(count)}</span>
        ) : null}
      </PopoverTrigger>
      <PopoverContent side="top" align="end" className="q-mem-pop">
        <ThreadMemoryPanel threadId={threadId} />
      </PopoverContent>
    </Popover>
  );
}

export function ThreadMemoryPanel({ threadId }: { threadId: string }) {
  const { t } = useTranslation("memory");
  const view = useMemory((state) => state.threads[threadId] ?? null);
  const error = useMemory((state) => state.threadErrors[threadId] ?? null);
  const pending = useMemory((state) => Boolean(state.pending[`thread:${threadId}`]));
  const canWrite = useMemoryCanWrite();

  if (!view) {
    return error ? (
      <p className="q-danger q-mem-pop-note" role="alert">
        {errorWords(error).message}
      </p>
    ) : (
      <p className="q-mem-pop-note">{t("loading")}</p>
    );
  }
  const sent = delivered(view.injections);
  const tokens = sent.reduce((sum, entry) => sum + entry.tokens, 0);
  return (
    <div className="q-mem-panel">
      <div className="hd">
        <span className="ttl">{t("thread.title")}</span>
        <Switch
          checked={!view.disabled}
          disabled={pending || !canWrite}
          aria-label={t("thread.use")}
          onCheckedChange={() => void setThreadMemoryDisabled(threadId, !view.disabled)}
        />
      </div>
      {view.disabled ? (
        <p className="q-mem-pop-note">{t("thread.disabled")}</p>
      ) : view.project?.excluded ? (
        <p className="q-mem-pop-note">
          {t("thread.projectExcluded", { project: view.project.display_name })}
        </p>
      ) : (
        <>
          <Section
            title={t("thread.sent")}
            meta={sent.length > 0 ? t("thread.tokens", { count: tokens }) : undefined}
          >
            {sent.length === 0 ? (
              <p className="q-mem-pop-note">{t("thread.nothingSent")}</p>
            ) : (
              <ul>
                {sent.map((entry) => (
                  <InjectionRow
                    key={`${entry.memory_id}:${entry.revision}:${entry.tier}`}
                    entry={entry}
                    threadId={threadId}
                    canWrite={canWrite}
                  />
                ))}
              </ul>
            )}
            {view.earlier_injections > 0 ? (
              <p className="q-mem-pop-note">
                {t("thread.earlier", { count: view.earlier_injections })}
              </p>
            ) : null}
          </Section>
          {view.created.length > 0 ? (
            <Section title={t("thread.saved")}>
              <ul>
                {view.created.map((memory) => (
                  <MemoryLine key={memory.id} memory={memory} />
                ))}
              </ul>
            </Section>
          ) : null}
          {view.updated.length > 0 ? (
            <Section title={t("thread.changed")}>
              <ul>
                {view.updated.map((memory) => (
                  <MemoryLine key={memory.id} memory={memory} />
                ))}
              </ul>
            </Section>
          ) : null}
        </>
      )}
      <div className="ft">
        <button type="button" className="q-link" onClick={() => openMemory()}>
          {t("thread.open")}
        </button>
      </div>
    </div>
  );
}

function Section({
  title,
  meta,
  children,
}: {
  title: string;
  meta?: string | undefined;
  children: React.ReactNode;
}) {
  return (
    <section className="sec">
      <div className="sh">
        <span>{title}</span>
        {meta ? <span className="q-num q-faint">{meta}</span> : null}
      </div>
      {children}
    </section>
  );
}

/**
 * The notes the session was shown. Withdrawal lines (`update`) are rein's
 * corrections, not notes the agent was given, so they are not listed.
 */
function delivered(injections: MemoryInjection[]): MemoryInjection[] {
  return injections.filter((entry) => entry.tier !== "update");
}

function InjectionRow({
  entry,
  threadId,
  canWrite,
}: {
  entry: MemoryInjection;
  threadId: string;
  canWrite: boolean;
}) {
  const { t } = useTranslation("memory");
  const [marked, setMarked] = useState(false);
  const reasons = entry.reasons
    .filter((reason) => !reason.startsWith("scope: ") && reason !== "title index")
    .map((reason) => reasonLabel(t, reason));
  const notRelevant = () => {
    setMarked(true);
    markNotRelevant(entry.memory_id, threadId)
      .then(() => pushToast({ title: t("delivery.notRelevantDone") }))
      .catch((error) => {
        setMarked(false);
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
      });
  };
  return (
    <li>
      {entry.title === null ? (
        <span className="q-faint it">{t("thread.deleted")}</span>
      ) : (
        <button type="button" className="it" onClick={() => openMemory(entry.memory_id)}>
          {entry.title}
        </button>
      )}
      <span className="meta">
        {entry.handle ? (
          <span className="q-mono" title={t("delivery.handle", { handle: entry.handle })}>
            {entry.handle}
          </span>
        ) : null}
        <span>{t(`tier.${entry.tier}`)}</span>
        {reasons.length > 0 ? <span>{reasons.join(" · ")}</span> : null}
        <span className="q-num">{t("thread.tokens", { count: entry.tokens })}</span>
        {canWrite && entry.title !== null ? (
          <button
            type="button"
            className="q-link q-mem-not-rel"
            disabled={marked}
            onClick={notRelevant}
          >
            {t("delivery.notRelevant")}
          </button>
        ) : null}
      </span>
    </li>
  );
}

function MemoryLine({ memory }: { memory: Memory }) {
  const { t } = useTranslation("memory");
  return (
    <li>
      <button type="button" className="it" onClick={() => openMemory(memory.id)}>
        {memory.title}
      </button>
      {memory.status !== "active" ? (
        <span className="meta">
          <span>{t(`status.${memory.status}`)}</span>
        </span>
      ) : null}
    </li>
  );
}
