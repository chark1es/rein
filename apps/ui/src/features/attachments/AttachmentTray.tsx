import "@/styles/draftAttachments.css";

import type { TFunction } from "i18next";
import { CircleAlertIcon, FileTextIcon, PencilIcon, RotateCcwIcon, XIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import { useIsPhone } from "@/hooks/use-media-query";
import { formatNumber, i18n } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { LazyImageAnnotator } from "./LazyMedia";
import { useTileUrl } from "./tileImage";
import { describeUploadFailure, formatBytes } from "./upload";
import { type AttachmentDraft, takeAnnotateRequest } from "./use-attachments";
import { useBlobUrl } from "./use-blob";

function progressPercent(task: AttachmentDraft): number {
  const { snapshot } = task;
  if (snapshot.phase === "done") return 100;
  if (snapshot.totalBytes <= 0) return 0;
  return Math.min(99, Math.round((snapshot.sentBytes / snapshot.totalBytes) * 100));
}

/** Short type label from the extension ("JSON", "PNG"), or "File" in the active language. */
export function fileKind(name: string): string {
  const dot = name.lastIndexOf(".");
  const ext = dot <= 0 ? "" : name.slice(dot + 1);
  return ext.length > 0 && ext.length <= 5
    ? ext.toUpperCase()
    : i18n.t("composer:attachments.file");
}

type ComposerT = TFunction<["composer", "common"]>;

function statusLine(t: ComposerT, task: AttachmentDraft): string {
  const { snapshot } = task;
  if (task.invalid) return t("attachments.status.notAttached");
  switch (snapshot.phase) {
    case "queued":
      return t("attachments.status.waiting");
    case "hashing":
      return t("attachments.status.reading");
    case "uploading":
      return t("attachments.status.uploading", {
        percent: formatNumber(progressPercent(task) / 100, { style: "percent" }),
      });
    case "committing":
      return t("attachments.status.finishing");
    case "done":
      return t("attachments.status.done", {
        kind: fileKind(task.file.name),
        size: formatBytes(snapshot.totalBytes),
      });
    case "failed":
      return t("attachments.status.failed");
    case "cancelled":
      return t("attachments.status.cancelled");
  }
}

/**
 * A restored image (a rewind, a reload) has no local bytes: its preview is
 * the daemon's thumbnail, with the file icon while it loads or if it has none.
 * It is asked for again when the connection comes back.
 */
function RestoredThumbnail({ id }: { id: string }) {
  const online = useApp((state) => state.connection.status === "online");
  const { url } = useBlobUrl(id, { thumbnail: true, enabled: online });
  const [broken, setBroken] = useState<string | null>(null);
  if (!url || broken === url) return <FileTextIcon className="q-icon s14" strokeWidth={1.5} />;
  return <img src={url} alt="" onError={() => setBroken(url)} />;
}

/**
 * Whether a chip's image can be drawn on: its bytes are here (picked or
 * pasted on this device, not a reference a reload or rewind brought back)
 * and it is an image the webview can decode.
 */
export function canAnnotate(task: AttachmentDraft): boolean {
  return (
    !task.restored &&
    !task.invalid &&
    task.previewUrl !== null &&
    task.file.size > 0 &&
    /^image\/(png|jpeg|webp|gif)$/.test(task.file.type)
  );
}

function Chip({ task, onRemove }: { task: AttachmentDraft; onRemove: () => void }) {
  const { t } = useTranslation(["composer", "common"]);
  const [editing, setEditing] = useState(false);
  const failed = Boolean(task.failure) && (task.invalid || task.snapshot.phase === "failed");
  const percent = progressPercent(task);
  const busy = !task.invalid && task.snapshot.phase !== "done" && task.snapshot.phase !== "failed";
  // A phone tile shows a small copy, never the full photo (`tileImage.ts`).
  const tile = useTileUrl(task.file, task.previewUrl, useIsPhone());
  /** The picture this webview could not read: no image to show or draw on. */
  const [broken, setBroken] = useState<string | null>(null);
  const readable = tile === null || broken !== tile;
  const tileUrl = readable ? tile : null;
  const image = tileUrl ? (
    <img src={tileUrl} alt="" onError={() => setBroken(tileUrl)} />
  ) : (
    <FileTextIcon className="q-icon s14" strokeWidth={1.5} />
  );
  const editable = readable && canAnnotate(task);
  // The browser adds a screenshot and asks for the editor on it (ADR-148).
  useEffect(() => {
    if (editable && takeAnnotateRequest(task.key)) setEditing(true);
  });

  return (
    <div
      className={cn("q-att", failed && "bad")}
      title={`${task.file.name} · ${formatBytes(task.restored?.size ?? task.file.size)}`}
    >
      {editable && task.previewUrl ? (
        <Tip label={t("attachments.annotate.open", { name: task.file.name })}>
          <button
            type="button"
            className="q-att-ic q-att-edit"
            onClick={() => setEditing(true)}
            aria-label={t("attachments.annotate.open", { name: task.file.name })}
          >
            {image}
            <span className="q-att-edit-badge" aria-hidden>
              <PencilIcon className="q-icon s12" strokeWidth={2} />
            </span>
          </button>
        </Tip>
      ) : (
        <span className="q-att-ic" aria-hidden>
          {task.previewUrl ? (
            image
          ) : task.restored?.mime.startsWith("image/") && task.thumbnail !== false && !failed ? (
            <RestoredThumbnail id={task.restored.id} />
          ) : failed ? (
            <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} />
          ) : (
            <FileTextIcon className="q-icon s14" strokeWidth={1.5} />
          )}
        </span>
      )}
      {editing ? (
        <LazyImageAnnotator
          itemKey={task.key}
          original={task.annotation?.original ?? task.file}
          initialMarks={task.annotation?.marks ?? []}
          annotated={Boolean(task.annotation)}
          onClose={() => setEditing(false)}
        />
      ) : null}
      <span className="q-att-tx">
        <span className="q-att-nm">{task.file.name}</span>
        {task.snapshot.phase === "hashing" && !task.invalid ? (
          // Reading the file before its upload has no number to show yet: a
          // bar holds the meta line's place until the percentage takes over.
          <LoadingState inline label={statusLine(t, task)} className="q-att-meta">
            <span className="flex h-[15px] items-center">
              <Skeleton width={52} height={7} />
            </span>
          </LoadingState>
        ) : (
          <span className="q-att-meta q-num">{statusLine(t, task)}</span>
        )}
      </span>
      <Tip label={t("common:remove")}>
        <button
          type="button"
          onClick={onRemove}
          aria-label={t("attachments.remove", { name: task.file.name })}
          className="q-att-x"
        >
          <XIcon className="q-icon s14" strokeWidth={2} aria-hidden />
        </button>
      </Tip>
      {busy ? (
        <span aria-hidden className="q-att-bar" style={{ transform: `scaleX(${percent / 100})` }} />
      ) : null}
    </div>
  );
}

/** One-line actionable upload failure, kept beside the chips it belongs to. */
export function AttachmentTray({
  tasks,
  onRemove,
  onRetry,
}: {
  tasks: AttachmentDraft[];
  onRemove: (key: string) => void;
  onRetry: (key: string) => void;
}) {
  const { t } = useTranslation(["composer", "common"]);
  if (tasks.length === 0) return null;
  const failures = tasks.filter(
    (task) => Boolean(task.failure) && (task.invalid || task.snapshot.phase === "failed"),
  );

  return (
    <fieldset className="q-att-tray" aria-label={t("attachments.label")}>
      <div className="q-att-list">
        {tasks.map((task) => (
          <Chip key={task.key} task={task} onRemove={() => onRemove(task.key)} />
        ))}
      </div>

      {failures.slice(0, 2).map((task) => {
        const failure = task.failure ? describeUploadFailure(task.failure, task.file.name) : null;
        return (
          <div
            key={`failure-${task.key}`}
            className="mt-1.5 flex items-start gap-2 rounded-lg border border-danger/40 bg-danger-soft/60 px-2 py-1.5"
          >
            <CircleAlertIcon className="mt-0.5 size-3.5 shrink-0 text-danger" aria-hidden />
            <div className="min-w-0 flex-1">
              <p className="text-small font-medium text-danger">
                {t("attachments.notAttached", { name: task.file.name })}
              </p>
              <p className="text-small leading-relaxed text-danger/85">
                {failure?.message}
                {failure?.hint ? ` ${failure.hint}` : ""}
              </p>
            </div>
            {!task.invalid ? (
              <button
                type="button"
                onClick={() => onRetry(task.key)}
                className="flex h-8 shrink-0 items-center gap-1 rounded-md border border-danger/40 px-1.5 text-small font-medium text-danger transition-colors duration-micro hover:bg-danger-soft focus-visible:ring-2 focus-visible:ring-focus focus-visible:outline-none sm:h-6"
              >
                <RotateCcwIcon className="size-3" aria-hidden />
                {t("common:retry")}
              </button>
            ) : null}
          </div>
        );
      })}
    </fieldset>
  );
}
