import "@/styles/memory.css";
import {
  ArchiveIcon,
  ArchiveRestoreIcon,
  ChevronLeftIcon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  Trash2Icon,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { PhoneBackButton } from "@/components/shell/PhoneNav";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button, buttonVariants } from "@/components/ui/button";
import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { Memory, MemoryDeliveryThread, MemoryRevision } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { harnessLabel } from "@/lib/entities";
import { formatAge, formatDateTime } from "@/lib/i18n";
import { navigate, pushToast } from "@/lib/store/appStore";
import {
  acceptMemory,
  deleteMemory,
  keepConflictSide,
  loadDeliveries,
  loadRevisions,
  reviewMemory,
  setMemoryArchived,
  setMemoryPinned,
  startThreadsFresh,
} from "./changes";
import { awaitsAcceptance, kindLabel, originLabel, scopeLabel } from "./labels";
import { MemoryEditor } from "./MemoryEditor";
import { closeMemory, openMemory } from "./routes";
import { loadMemory, useMemory, useMemoryCanWrite } from "./store";

/** One memory, pushed in the main area in place of the list. */
export function MemoryDetail({ id }: { id: string }) {
  const { t } = useTranslation(["memory", "common"]);
  const isPhone = useIsPhone();
  const memory = useMemory((state) => state.items[id] ?? null);
  const missing = useMemory((state) => Boolean(state.missing[id]));
  const [loadError, setLoadError] = useState<string | null>(null);
  const deliveries = useDeliveries(memory ? id : null, memory?.revision ?? 0);
  // The editor and the note it opened on live here, so that neither a change
  // nor a deletion elsewhere takes what the person is typing.
  const [editing, setEditing] = useState(false);
  const [edited, setEdited] = useState<Memory>();
  const onEdit = (note: Memory) => {
    setEdited(note);
    setEditing(true);
  };

  useEffect(() => {
    setLoadError(null);
    loadMemory(id).catch((error) => setLoadError(errorWords(toProtoError(error)).message));
    void loadRevisions(id);
  }, [id]);

  const back = (
    <Button variant="ghost" className="q-mem-back" onClick={closeMemory}>
      <ChevronLeftIcon strokeWidth={1.5} aria-hidden />
      {t("title")}
    </Button>
  );

  let content: React.ReactNode;
  if (memory) content = <Loaded memory={memory} deliveries={deliveries} onEdit={onEdit} />;
  else if (missing) {
    content = (
      <div className="q-empty q-mem-empty">
        <h3>{t("detail.gone")}</h3>
        <p>{t("detail.goneBody")}</p>
      </div>
    );
  } else if (loadError) {
    content = (
      <div className="q-empty q-mem-empty" role="alert">
        <h3>{t("errors.detail")}</h3>
        <p>{loadError}</p>
      </div>
    );
  } else content = <DetailSkeleton />;

  return (
    <main className="q-main" aria-label={memory?.title ?? t("title")}>
      {isPhone ? (
        // A pushed screen's back control, like the list's own (ADR-166).
        <div className="q-ph-nav">
          <PhoneBackButton label={t("title")} onClick={closeMemory} />
          <span className="ttl" />
          <span />
        </div>
      ) : (
        <header className="q-page-head q-mem-head q-mem-head-detail">
          {back}
          <span className="grow" />
          {memory ? <Actions memory={memory} deliveries={deliveries} onEdit={onEdit} /> : null}
        </header>
      )}
      <div className={isPhone ? "q-ph-body" : "q-page"}>
        <div className="q-mem-detail">
          {content}
          {isPhone && memory ? (
            <div className="q-mem-ph-actions">
              <Actions memory={memory} deliveries={deliveries} onEdit={onEdit} />
            </div>
          ) : null}
        </div>
      </div>
      <MemoryEditor
        open={editing}
        memory={edited}
        review={edited?.status === "suggested"}
        onClose={() => setEditing(false)}
        onSaved={(saved) => {
          // An accepted suggestion can become another memory.
          if (saved && saved.id !== edited?.id) openMemory(saved.id);
        }}
      />
    </main>
  );
}

/** Who holds a memory now (ADR-243), and a way to read it again. */
type Deliveries = {
  threads: MemoryDeliveryThread[];
  reload: () => void;
};

/** The note on screen, who holds it, and the way to edit it. */
type NoteProps = {
  memory: Memory;
  deliveries: Deliveries;
  onEdit: (memory: Memory) => void;
};

function useDeliveries(id: string | null, revision: number): Deliveries {
  const [threads, setThreads] = useState<MemoryDeliveryThread[]>([]);
  const [tick, setTick] = useState(0);
  const reload = useCallback(() => setTick((value) => value + 1), []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new revision or a reload reads it again
  useEffect(() => {
    if (!id) return;
    let live = true;
    loadDeliveries(id)
      .then((next) => {
        if (live) setThreads(next);
      })
      .catch(() => {
        if (live) setThreads([]);
      });
    return () => {
      live = false;
    };
  }, [id, revision, tick]);
  return { threads, reload };
}

/** Starts the threads fresh and says how it went. */
async function startFresh(
  t: ReturnType<typeof useTranslation<["memory", "common"]>>["t"],
  threads: MemoryDeliveryThread[],
): Promise<void> {
  const result = await startThreadsFresh(threads.map((thread) => thread.thread_id));
  if (result.started.length > 0) {
    pushToast({ title: t("delivery.started", { count: result.started.length }) });
  }
  if (result.skipped.length > 0) {
    pushToast({
      title: t("delivery.skipped", { count: result.skipped.length }),
      variant: "error",
    });
  }
}

/**
 * A confirmation that says what happens to threads that already hold the
 * note (DESIGN §4.7), with a second way out that also starts them fresh.
 */
function DeliveryConfirm({
  open,
  title,
  body,
  confirmLabel,
  freshLabel,
  holders,
  tone,
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  title: string;
  body: string;
  confirmLabel: string;
  freshLabel: string;
  holders: number;
  tone: "destructive" | "default";
  onOpenChange: (open: boolean) => void;
  onConfirm: (fresh: boolean) => void;
}) {
  const { t } = useTranslation(["memory", "common"]);
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next, details) => {
        onOpenChange(next);
        if (!next && details.returnValue === "confirm") onConfirm(false);
        if (!next && details.returnValue === "fresh") onConfirm(true);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>
            {body} {t("delivery.lead")}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose className={buttonVariants({ variant: "ghost" })}>
            {t("common:cancel")}
          </AlertDialogClose>
          {holders > 0 ? (
            <AlertDialogClose value="fresh" className={buttonVariants({ variant: "secondary" })}>
              {freshLabel}
            </AlertDialogClose>
          ) : null}
          <AlertDialogClose value="confirm" className={buttonVariants({ variant: tone })}>
            {confirmLabel}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function Actions({ memory, deliveries, onEdit }: NoteProps) {
  const { t } = useTranslation(["memory", "common"]);
  const pending = useMemory((state) => state.pending);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [confirmUnpin, setConfirmUnpin] = useState(false);
  const canWrite = useMemoryCanWrite();
  const holders = deliveries.threads;
  if (memory.status === "suggested" || !canWrite) return null;
  const busy = (kind: string) => Boolean(pending[`${memory.id}:${kind}`]);
  const archived = memory.status === "archived" || memory.status === "superseded";
  const run = (action: () => Promise<void>) => {
    action().catch((error) =>
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
    );
  };
  return (
    <>
      <Tip label={memory.pinned ? t("actions.unpin") : t("actions.pin")}>
        <Button
          variant="ghost"
          size="icon"
          aria-label={memory.pinned ? t("actions.unpin") : t("actions.pin")}
          disabled={busy("pin")}
          onClick={() =>
            memory.pinned && holders.length > 0
              ? setConfirmUnpin(true)
              : run(() => setMemoryPinned(memory.id, !memory.pinned))
          }
        >
          {memory.pinned ? (
            <PinOffIcon strokeWidth={1.5} aria-hidden />
          ) : (
            <PinIcon strokeWidth={1.5} aria-hidden />
          )}
        </Button>
      </Tip>
      <Tip label={archived ? t("actions.restore") : t("actions.archive")}>
        <Button
          variant="ghost"
          size="icon"
          aria-label={archived ? t("actions.restore") : t("actions.archive")}
          disabled={busy("archive")}
          onClick={() => run(() => setMemoryArchived(memory.id, !archived))}
        >
          {archived ? (
            <ArchiveRestoreIcon strokeWidth={1.5} aria-hidden />
          ) : (
            <ArchiveIcon strokeWidth={1.5} aria-hidden />
          )}
        </Button>
      </Tip>
      <Tip label={t("common:delete")}>
        <Button
          variant="ghost"
          size="icon"
          aria-label={t("common:delete")}
          disabled={busy("delete")}
          onClick={() => setConfirmDelete(true)}
        >
          <Trash2Icon strokeWidth={1.5} aria-hidden />
        </Button>
      </Tip>
      <Button variant="secondary" onClick={() => onEdit(memory)}>
        <PencilIcon strokeWidth={1.5} aria-hidden />
        {t("common:edit")}
      </Button>
      <DeliveryConfirm
        open={confirmDelete}
        title={t("delete.title")}
        body={t("delete.body")}
        confirmLabel={t("common:delete")}
        freshLabel={t("delivery.deleteAndFresh", { count: holders.length })}
        holders={holders.length}
        tone="destructive"
        onOpenChange={setConfirmDelete}
        onConfirm={(fresh) =>
          run(async () => {
            await deleteMemory(memory.id);
            if (fresh) await startFresh(t, holders);
            closeMemory();
          })
        }
      />
      <DeliveryConfirm
        open={confirmUnpin}
        title={t("delivery.unpinTitle")}
        body={t("delivery.unpinBody")}
        confirmLabel={t("actions.unpin")}
        freshLabel={t("delivery.unpinAndFresh", { count: holders.length })}
        holders={holders.length}
        tone="default"
        onOpenChange={setConfirmUnpin}
        onConfirm={(fresh) =>
          run(async () => {
            await setMemoryPinned(memory.id, false);
            if (fresh) {
              await startFresh(t, holders);
              deliveries.reload();
            }
          })
        }
      />
    </>
  );
}

function Loaded({ memory, deliveries, onEdit }: NoteProps) {
  const { t } = useTranslation(["memory", "common"]);
  const conflict =
    memory.status === "active" && memory.conflicts_with ? memory.conflicts_with : null;
  return (
    <article className="q-mem-article">
      <h2 className="q-mem-title">{memory.title}</h2>
      <p className="q-mem-prov">
        <span>{scopeLabel(t, memory)}</span>
        <span>{kindLabel(t, memory.kind)}</span>
        <span>{originLabel(t, memory)}</span>
        <span>{t("detail.updated", { age: formatAge(memory.updated_at) })}</span>
      </p>
      {memory.status === "suggested" ? <Suggestion memory={memory} onEdit={onEdit} /> : null}
      {conflict ? <ConflictPair memory={memory} otherId={conflict} /> : null}
      {!conflict && awaitsAcceptance(memory) ? <AcceptNote memory={memory} /> : null}
      {memory.files_missing_at ? (
        <p className="q-banner q-mem-stale">{t("detail.outOfDate")}</p>
      ) : null}
      {memory.status === "archived" || memory.status === "superseded" ? (
        <p className="q-mem-state">{t(`detail.${memory.status}`)}</p>
      ) : null}
      {memory.body ? (
        <div className="q-mem-body">{memory.body}</div>
      ) : (
        <p className="q-mem-body empty">{t("detail.noBody")}</p>
      )}
      {memory.tags.length > 0 ? (
        <ul className="q-mem-tags" aria-label={t("detail.tags")}>
          {memory.tags.map((tag) => (
            <li key={tag}>{tag}</li>
          ))}
        </ul>
      ) : null}
      <Facts memory={memory} />
      <Delivered deliveries={deliveries} />
      <History id={memory.id} />
    </article>
  );
}

/** A suggestion is a decision the person makes: the one bordered block. */
function Suggestion({ memory, onEdit }: Omit<NoteProps, "deliveries">) {
  const { t } = useTranslation(["memory", "common"]);
  const pending = useMemory((state) => Boolean(state.pending[`${memory.id}:review`]));
  const target = useMemory((state) =>
    memory.proposal && memory.proposal.kind !== "create"
      ? (state.items[memory.proposal.target] ?? null)
      : null,
  );
  const canWrite = useMemoryCanWrite();
  const proposal = memory.proposal;
  useEffect(() => {
    if (proposal && proposal.kind !== "create") {
      loadMemory(proposal.target).catch(() => undefined);
    }
  }, [proposal]);
  const agent = memory.source_harness ? harnessLabel(memory.source_harness) : null;
  const who = agent ?? t("suggestion.outside");
  const decide = (decision: "accept" | "reject") => {
    reviewMemory(memory.id, { decision })
      .then((result) => {
        if (decision === "reject" || !result) closeMemory();
        else if (result.id !== memory.id) openMemory(result.id);
      })
      .catch((error) =>
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
      );
  };
  const targetTitle = target?.title ?? t("suggestion.aMemory");
  return (
    <section className="q-mem-review" aria-label={t("suggestion.label")}>
      <p className="lead">
        {proposal?.kind === "update"
          ? t("suggestion.update", { agent: who, target: targetTitle })
          : proposal?.kind === "forget"
            ? t("suggestion.forget", { agent: who, target: targetTitle })
            : t("suggestion.create", { agent: who })}
      </p>
      {proposal && proposal.kind !== "create" && proposal.reason ? (
        <p className="rsn">{t("suggestion.reason", { reason: proposal.reason })}</p>
      ) : null}
      {proposal?.kind === "update" && target ? (
        <div className="was">
          <span className="k">{t("suggestion.now")}</span>
          <span>{target.body || target.title}</span>
        </div>
      ) : null}
      {canWrite ? null : <p className="rsn">{t("detail.readOnly")}</p>}
      <div className="acts" hidden={!canWrite}>
        <Button variant="secondary" disabled={pending} onClick={() => decide("reject")}>
          {t("suggestion.reject")}
        </Button>
        <span className="gap" />
        {proposal?.kind === "forget" ? null : (
          <Button variant="ghost" disabled={pending} onClick={() => onEdit(memory)}>
            {t("suggestion.edit")}
          </Button>
        )}
        <Button disabled={pending} onClick={() => decide("accept")}>
          {proposal?.kind === "forget" ? t("suggestion.acceptForget") : t("suggestion.accept")}
        </Button>
      </div>
    </section>
  );
}

/**
 * Two thread lineages wrote different versions within a week (ADR-240).
 * Only the newer is sent to agents; the person keeps one, and the other is
 * replaced by it.
 */
function ConflictPair({ memory, otherId }: { memory: Memory; otherId: string }) {
  const { t } = useTranslation("memory");
  const other = useMemory((state) => state.items[otherId] ?? null);
  const pending = useMemory(
    (state) =>
      Boolean(state.pending[`${memory.id}:keep`]) || Boolean(state.pending[`${otherId}:keep`]),
  );
  const canWrite = useMemoryCanWrite();
  useEffect(() => {
    loadMemory(otherId).catch(() => undefined);
  }, [otherId]);
  const keep = (keepId: string, dropId: string) => {
    keepConflictSide(keepId, dropId)
      .then((kept) => {
        if (kept && kept.id !== memory.id) openMemory(kept.id);
      })
      .catch((error) =>
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
      );
  };
  const sides = other ? [memory, other] : [memory];
  return (
    <section className="q-mem-review q-mem-pair" aria-label={t("conflict.label")}>
      <p className="lead">{t("conflict.lead")}</p>
      {canWrite ? null : <p className="rsn">{t("detail.readOnly")}</p>}
      <ul className="q-mem-pair-sides">
        {sides.map((side) => (
          <li key={side.id} className="q-mem-pair-side">
            <span className="k">
              {side.id === memory.id ? t("conflict.thisVersion") : t("conflict.otherVersion")}
              {" · "}
              {originLabel(t, side)}
              {" · "}
              {formatAge(side.updated_at)}
            </span>
            <span className="stl">{side.title}</span>
            {side.body ? <span className="sbd">{side.body}</span> : null}
            <Button
              variant="secondary"
              className="keep"
              hidden={!canWrite}
              disabled={pending || !other}
              onClick={() => keep(side.id, side.id === memory.id ? otherId : memory.id)}
            >
              {t("conflict.keep")}
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** An agent's note in use that the person has not stood behind yet. */
function AcceptNote({ memory }: { memory: Memory }) {
  const { t } = useTranslation("memory");
  const pending = useMemory((state) => Boolean(state.pending[`${memory.id}:accept`]));
  const canWrite = useMemoryCanWrite();
  if (!canWrite) return null;
  return (
    <div className="q-banner q-mem-accept">
      <span className="msg">{t("detail.notAccepted")}</span>
      <Button
        variant="ghost"
        disabled={pending}
        onClick={() =>
          void acceptMemory(memory.id).catch((error) =>
            pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
          )
        }
      >
        {t("detail.accept")}
      </Button>
    </div>
  );
}

function Facts({ memory }: { memory: Memory }) {
  const { t } = useTranslation("memory");
  const rows: [string, React.ReactNode][] = [
    [t("facts.kind"), kindLabel(t, memory.kind)],
    [t("facts.scope"), scopeLabel(t, memory)],
    [t("facts.origin"), originLabel(t, memory)],
    [
      t("facts.accepted"),
      memory.author === "person" || memory.accepted ? t("facts.yes") : t("facts.no"),
    ],
  ];
  if (memory.local_only) rows.push([t("facts.sync"), t("facts.localOnly")]);
  if (memory.source_thread_id) {
    const threadId = memory.source_thread_id;
    rows.push([
      t("facts.source"),
      <button
        key="source"
        type="button"
        className="q-link"
        onClick={() => navigate({ kind: "thread", threadId })}
      >
        {memory.source_thread_title || t("facts.sourceThread")}
      </button>,
    ]);
  }
  rows.push(
    [t("facts.created"), formatDateTime(memory.created_at)],
    [t("facts.updated"), formatDateTime(memory.updated_at)],
    [
      t("facts.used"),
      memory.injected_count > 0
        ? t("facts.usedCount", { count: memory.injected_count })
        : t("facts.neverUsed"),
    ],
  );
  if (memory.last_used_at) {
    rows.push([t("facts.lastUsed"), formatAge(memory.last_used_at)]);
  }
  return (
    <dl className="q-mem-facts">
      {rows.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/**
 * "Sent to N live threads" (ADR-243): the conversations that hold this note
 * now, and Start them fresh, the one way to take it back out of them.
 */
function Delivered({ deliveries }: { deliveries: Deliveries }) {
  const { t } = useTranslation(["memory", "common"]);
  const canWrite = useMemoryCanWrite();
  const [busy, setBusy] = useState(false);
  const threads = deliveries.threads;
  if (threads.length === 0) return null;
  const start = () => {
    setBusy(true);
    startFresh(t, threads)
      .then(() => deliveries.reload())
      .catch((error) =>
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" }),
      )
      .finally(() => setBusy(false));
  };
  return (
    <section className="q-mem-history q-mem-sent" aria-labelledby="memory-sent">
      <h3 id="memory-sent">{t("delivery.count", { count: threads.length })}</h3>
      <p className="q-mem-sent-lead">{t("delivery.lead")}</p>
      <ul className="q-mem-sent-list">
        {threads.map((thread) => (
          <li key={thread.thread_id} className="q-mem-sent-row">
            <button
              type="button"
              className="q-link q-mem-sent-ttl"
              onClick={() => navigate({ kind: "thread", threadId: thread.thread_id })}
            >
              {thread.title || t("facts.sourceThread")}
            </button>
            <span className="q-faint q-mem-sent-when">
              {thread.working ? t("delivery.working") : formatAge(thread.at)}
            </span>
          </li>
        ))}
      </ul>
      {canWrite ? (
        <Button variant="secondary" disabled={busy} onClick={start}>
          {t("delivery.startCount", { count: threads.length })}
        </Button>
      ) : null}
    </section>
  );
}

function History({ id }: { id: string }) {
  const { t } = useTranslation("memory");
  const revisions = useMemory((state) => state.revisions[id]);
  if (!revisions || revisions.length === 0) return null;
  return (
    <section className="q-mem-history" aria-labelledby="memory-history">
      <h3 id="memory-history">{t("history.title")}</h3>
      <ol>
        {revisions.map((revision) => (
          <Revision key={revision.revision} revision={revision} />
        ))}
      </ol>
    </section>
  );
}

function Revision({ revision }: { revision: MemoryRevision }) {
  const { t } = useTranslation("memory");
  return (
    <li>
      <details>
        <summary>
          <span className="n q-num">{t("history.revision", { n: revision.revision })}</span>
          <span className="who">{actorLabel(t, revision.actor)}</span>
          {revision.reason ? (
            <span className="why">{revisionReason(t, revision.reason)}</span>
          ) : null}
          <span className="when">{formatAge(revision.at)}</span>
        </summary>
        <div className="snap">
          <div className="stl">{revision.snapshot.title}</div>
          {revision.snapshot.body ? <div className="sbd">{revision.snapshot.body}</div> : null}
        </div>
      </details>
    </li>
  );
}

type MemoryT = ReturnType<typeof useTranslation<"memory">>["t"];

/** The daemon names rein's own changes in a fixed vocabulary; an agent's own reason is shown as written. */
const KNOWN_REASONS = {
  "written in rein": "written",
  "edited in rein": "edited",
  pinned: "pinned",
  unpinned: "unpinned",
  archived: "archived",
  restored: "restored",
  accepted: "accepted",
  "kept in a conflict": "kept",
  "the other side of a conflict was kept": "replacedInConflict",
  "edited before accepting": "editedBeforeAccepting",
  "remembered by an agent": "remembered",
  "proposed by an outside agent": "outside",
  "unused for too long": "unused",
  "edited as Markdown": "editedMarkdown",
  "written as Markdown": "writtenMarkdown",
  "removed from the Markdown text": "removedMarkdown",
  "imported from a file": "importedFile",
  "imported from Claude Code": "importedClaude",
} as const;

function revisionReason(t: MemoryT, reason: string): string {
  const key = KNOWN_REASONS[reason as keyof typeof KNOWN_REASONS];
  return key ? t(`history.reasons.${key}`) : reason;
}

function actorLabel(t: MemoryT, actor: string): string {
  if (actor === "you") return t("history.you");
  if (actor.startsWith("rein (")) return t("history.retention");
  return actor;
}

function DetailSkeleton() {
  const { t } = useTranslation("memory");
  return (
    <LoadingState label={t("loadingOne")} className="q-mem-article">
      <Skeleton width="56%" height={16} />
      <div className="q-mem-prov">
        <Skeleton width="36%" height={9} />
      </div>
      <SkeletonText lines={4} className="q-mem-skel-body" />
    </LoadingState>
  );
}
