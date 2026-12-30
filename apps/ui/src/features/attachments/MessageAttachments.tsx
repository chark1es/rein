import { DownloadIcon, FileTextIcon, ImageOffIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { Attachment } from "@/gen";
import { getClient, pushToast } from "@/lib/store/appStore";
import { deviceImageOf } from "@/lib/store/cache/threadCache";
import { cn } from "@/lib/utils";
import { saveBlob } from "./download";
import { attachmentKey } from "./keys";
import { LazyImageViewer } from "./LazyMedia";
import { formatBytes } from "./upload";
import { useBlobUrl, useDeviceImage } from "./use-blob";

function isImage(mime: string): boolean {
  return mime.startsWith("image/");
}

/**
 * An attachment shown from the saved copy: an image this device kept, else its
 * name and size. There is nothing to fetch or download until the thread
 * reloads from the computer.
 */
function SavedAttachment({ attachment }: { attachment: Attachment }) {
  const { t } = useTranslation("thread");
  const url = useDeviceImage(deviceImageOf(attachment));
  if (url) {
    return (
      <div className="relative aspect-[4/3] min-h-24 w-full overflow-hidden rounded-lg border border-line bg-bg-side">
        <img src={url} alt={attachment.name} className="size-full object-cover" />
        <span
          className="absolute inset-x-0 bottom-0 truncate border-t border-line bg-bg-raised px-2 py-1 text-start text-small text-fg"
          aria-hidden
        >
          {attachment.name}
        </span>
      </div>
    );
  }
  return (
    <div className="flex min-h-12 w-full items-center gap-2 rounded-lg border border-line bg-bg-sunk px-3 py-2">
      <FileTextIcon className="size-4 shrink-0 text-fg-3" aria-hidden />
      <div className="min-w-0 flex-1">
        <p className="truncate text-small font-medium text-fg">{attachment.name}</p>
        <p className="text-small tabular text-fg-3">
          {formatBytes(attachment.size)} · {t("attachments.notSavedOffline")}
        </p>
      </div>
    </div>
  );
}

function DownloadButton({ attachment, className }: { attachment: Attachment; className?: string }) {
  const { t } = useTranslation("thread");
  const [busy, setBusy] = useState(false);

  const download = async () => {
    if (busy) return;
    setBusy(true);
    try {
      await saveBlob(getClient(), attachment.id, attachment.name);
    } catch (error) {
      pushToast({
        variant: "error",
        title: t("attachments.downloadFailed", { name: attachment.name }),
        description: t("attachments.downloadHint", {
          message: error instanceof Error ? error.message : t("attachments.notSent"),
        }),
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Tip label={t("attachments.download", { name: attachment.name })}>
      <button
        type="button"
        onClick={() => void download()}
        aria-label={t("attachments.download", { name: attachment.name })}
        className={cn(
          "flex size-11 shrink-0 items-center justify-center rounded-md text-fg-3 transition-colors duration-micro hover:bg-bg hover:text-fg focus-visible:ring-2 focus-visible:ring-focus focus-visible:outline-none disabled:opacity-(--disabled-opacity) sm:size-7",
          className,
        )}
        disabled={busy}
      >
        <DownloadIcon className="size-3.5" aria-hidden />
      </button>
    </Tip>
  );
}

function Thumbnail({ attachment, onOpen }: { attachment: Attachment; onOpen: () => void }) {
  const { t } = useTranslation("thread");
  const { url, loading, error } = useBlobUrl(attachment.id, { thumbnail: true });

  if (error) {
    return (
      <div className="flex min-h-24 flex-col items-start justify-between gap-1 rounded-lg border border-line bg-bg-side p-2">
        <ImageOffIcon className="size-4 text-fg-3" aria-hidden />
        <div className="min-w-0">
          <p className="truncate text-small text-fg-2">{attachment.name}</p>
          <p className="text-small text-fg-3">{t("attachments.noPreview")}</p>
        </div>
        <DownloadButton attachment={attachment} className="self-end" />
      </div>
    );
  }

  return (
    <Tip lazy label={`${attachment.name} · ${formatBytes(attachment.size)}`}>
      <button
        type="button"
        onClick={onOpen}
        aria-label={t("attachments.open", { name: attachment.name })}
        className="group relative aspect-[4/3] min-h-24 w-full overflow-hidden rounded-lg border border-line bg-bg-side focus-visible:ring-2 focus-visible:ring-focus focus-visible:outline-none"
      >
        {loading || !url ? (
          // The image's own frame, filled after the shared 180 ms wait.
          <span className="q-skel-wait absolute inset-0" aria-hidden>
            <Skeleton shape="block" className="size-full rounded-none" />
          </span>
        ) : (
          <img
            src={url}
            alt={attachment.name}
            loading="lazy"
            className="size-full object-cover transition-transform duration-popup ease-enter group-hover:scale-[1.015]"
          />
        )}
        <span className="absolute inset-x-0 bottom-0 truncate border-t border-line bg-bg-raised px-2 py-1 text-start text-small text-fg">
          {attachment.name}
        </span>
      </button>
    </Tip>
  );
}

/** Images render as a thumbnail grid, other files as labelled rows. */
export function MessageAttachments({
  attachments,
  align = "start",
}: {
  attachments: Attachment[];
  align?: "start" | "end";
}) {
  const [open, setOpen] = useState<number | null>(null);
  if (attachments.length === 0) return null;

  const images = attachments.filter((attachment) => isImage(attachment.mime));
  // The viewer pages through the images that can be fetched.
  const viewable = images.filter((attachment) => attachment.id);
  const files = attachments.filter((attachment) => !isImage(attachment.mime));

  return (
    <div className={cn("flex max-w-[68ch] flex-col gap-1.5", align === "end" && "items-end")}>
      {images.length > 0 ? (
        <div className="grid w-full max-w-[430px] grid-cols-2 gap-1.5 sm:grid-cols-3">
          {images.map((attachment, index) =>
            attachment.id ? (
              <Thumbnail
                key={attachmentKey(attachment, index)}
                attachment={attachment}
                onOpen={() => setOpen(viewable.indexOf(attachment))}
              />
            ) : (
              <SavedAttachment key={attachmentKey(attachment, index)} attachment={attachment} />
            ),
          )}
        </div>
      ) : null}

      {files.length > 0 ? (
        <div className="flex w-full max-w-[430px] flex-col gap-1">
          {files.map((attachment, index) =>
            !attachment.id ? (
              <SavedAttachment key={attachmentKey(attachment, index)} attachment={attachment} />
            ) : (
              <div
                key={attachmentKey(attachment, index)}
                className="flex h-12 items-center gap-2 rounded-lg border border-line bg-bg-side px-2 sm:h-9"
              >
                <FileTextIcon className="size-4 shrink-0 text-fg-3" aria-hidden />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-small font-medium text-fg">{attachment.name}</p>
                  <p className="text-small tabular text-fg-3">
                    {formatBytes(attachment.size)} · {attachment.mime}
                  </p>
                </div>
                <DownloadButton attachment={attachment} />
              </div>
            ),
          )}
        </div>
      ) : null}

      {open !== null && viewable[open] ? (
        <LazyImageViewer
          images={viewable}
          index={open}
          onIndexChange={setOpen}
          onClose={() => setOpen(null)}
        />
      ) : null}
    </div>
  );
}
