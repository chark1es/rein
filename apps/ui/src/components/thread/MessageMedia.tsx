/**
 * Images an agent shows and files it cites, inside one thread message
 * (ADR-128). Every path is the thread host's: the view never loads it. An
 * image goes through the daemon into the blob store and comes back as an
 * attachment; a file opens in rein's own IDE, Preview or image viewer.
 */
import { FileIcon, ImageIcon, ImageOffIcon } from "lucide-react";
import {
  createContext,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  type RefObject,
  useCallback,
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { Skeleton } from "@/components/ui/skeleton";
import { Tip, Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { whenBackOnline } from "@/features/attachments/download";
import { LazyImageViewer } from "@/features/attachments/LazyMedia";
import {
  blobAsAttachment,
  type ResolvedImage,
  resolveMessageImage,
  threadClient,
} from "@/features/attachments/messageImages";
import { useBlobUrl } from "@/features/attachments/use-blob";
import { isMarkdownPath } from "@/features/preview/fileActions";
import { isHtmlPath } from "@/features/preview/htmlPreview";
import type { Attachment, BlobInfo } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import {
  destinationForDaemon,
  fileBasename,
  isImagePath,
  type LocalRef,
  labelIsThePath,
  parseFileRef,
  parseInlineCodeRef,
  parseLocalRef,
  positionSuffix,
  workspaceRelative,
} from "@/lib/fileRefs";
import { i18n } from "@/lib/i18n";
import { OPEN_LAYER } from "@/lib/openLayer";
import { getState, openInIde, openPreview } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

/** The thread a message belongs to, for the daemon that resolves its paths. */
export type MessageThread = {
  /** The thread's id as the view keys it (scoped to its computer). */
  threadId: string;
  /** The workspace on the thread's host. */
  workspace: string;
  /** The message is still being written: the daemon has not recorded it. */
  streaming: boolean;
};

/** How often something was opened from a message. */
let openings = 0;

/** What is open beside or over the conversation; null for a place with nothing in it. */
function openNow(): (string | null)[] {
  const { layout, preview, newThreadOpen } = getState().ui;
  return [
    layout.view === "ide" ? "ide" : null,
    layout.panelOpen ? layout.panelTab : null,
    preview ? `${preview.threadId} ${preview.path}` : null,
    newThreadOpen ? "draft" : null,
  ];
}

/**
 * Notes that something opens now, and answers later whether it is still the
 * last: an image that took long must not open over what was opened since.
 */
function noteOpening(): () => boolean {
  openings += 1;
  const mine = openings;
  const before = openNow();
  const layers = new Set(document.querySelectorAll(OPEN_LAYER));
  return () =>
    mine === openings &&
    openNow().every((open, place) => open === null || open === before[place]) &&
    [...document.querySelectorAll(OPEN_LAYER)].every((layer) => layers.has(layer));
}

export const MessageThreadContext = createContext<MessageThread | null>(null);

/** `node` is read when the viewer opens: a retried image has a new element. */
type GalleryEntry = { node: RefObject<HTMLElement | null>; image: Attachment };

type Gallery = {
  register: (key: string, entry: GalleryEntry) => () => void;
  open: (key: string) => void;
  openOne: (image: Attachment) => void;
};

const GalleryContext = createContext<Gallery | null>(null);

/**
 * The images of one message, in the order they appear, so the viewer opened
 * from one of them steps through the others (← and → inside the viewer).
 */
export function MessageGallery({ children }: { children: ReactNode }) {
  const thread = useContext(MessageThreadContext);
  const entries = useRef(new Map<string, GalleryEntry>());
  const [open, setOpen] = useState<{ images: Attachment[]; index: number } | null>(null);

  const register = useCallback((key: string, entry: GalleryEntry) => {
    entries.current.set(key, entry);
    return () => {
      if (entries.current.get(key) === entry) entries.current.delete(key);
    };
  }, []);

  const gallery = useMemo<Gallery>(
    () => ({
      register,
      open: (key) => {
        const ordered = [...entries.current.entries()].sort(([, a], [, b]) => {
          const from = a.node.current;
          const to = b.node.current;
          // One that failed has no element: after the ones on screen.
          if (!from || !to) return from ? -1 : to ? 1 : 0;
          return from.compareDocumentPosition(to) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1;
        });
        const index = ordered.findIndex(([entryKey]) => entryKey === key);
        if (index < 0) return;
        noteOpening();
        setOpen({ images: ordered.map(([, entry]) => entry.image), index });
      },
      openOne: (image) => setOpen({ images: [image], index: 0 }),
    }),
    [register],
  );

  // Looked up only while the viewer is open: a message with no image open
  // needs no connection.
  const client = open && thread ? threadClient(thread.threadId) : null;

  return (
    <GalleryContext.Provider value={gallery}>
      {children}
      {open ? (
        <LazyImageViewer
          images={open.images}
          index={open.index}
          client={client}
          onIndexChange={(index) => setOpen((current) => (current ? { ...current, index } : null))}
          onClose={() => setOpen(null)}
        />
      ) : null}
    </GalleryContext.Provider>
  );
}

function useResolvedImage(
  thread: MessageThread | null,
  path: string | null,
): ResolvedImage | "loading" | "failed" {
  const [state, setState] = useState<ResolvedImage | "loading" | "failed">("loading");
  const threadId = thread?.threadId ?? null;
  const streaming = thread?.streaming ?? false;
  useEffect(() => {
    // A message still being written is not in the journal yet: the daemon
    // would refuse its paths. Ask once it is.
    if (!threadId || !path || streaming) {
      setState("loading");
      return;
    }
    let live = true;
    let stopRetry: (() => void) | null = null;
    const resolve = () => {
      setState("loading");
      resolveMessageImage(threadId, path)
        .then((answer) => {
          if (live) setState(answer);
        })
        .catch(() => {
          if (!live) return;
          setState("failed");
          // No answer came: ask once more each time the connection returns.
          const client = threadClient(threadId);
          if (client) stopRetry = whenBackOnline(client, resolve);
        });
    };
    resolve();
    return () => {
      live = false;
      stopRetry?.();
    };
  }, [threadId, path, streaming]);
  return state;
}

function unavailableText(state: Exclude<ResolvedImage, { state: "ready" }> | "failed"): string {
  if (state === "failed") return i18n.t("thread:messageImage.failed");
  switch (state.reason) {
    case "missing":
      return i18n.t("thread:messageImage.missing");
    case "too_large":
      return i18n.t("thread:messageImage.tooLarge");
    case "not_an_image":
      return i18n.t("thread:messageImage.notAnImage");
    default:
      return i18n.t("thread:messageImage.unavailable");
  }
}

/** The quiet line an image becomes when there is nothing to show. */
function ImageFallback({ name, reason }: { name: string; reason?: string }) {
  return (
    <span className="md-img-missing">
      <ImageOffIcon aria-hidden strokeWidth={1.75} />
      <span className="md-img-missing-name">{name}</span>
      {reason ? <span className="md-img-missing-why">{reason}</span> : null}
    </span>
  );
}

function ReadyImage({ blob, label }: { blob: BlobInfo; label: string }) {
  const { t } = useTranslation("thread");
  const thread = useContext(MessageThreadContext);
  const gallery = useContext(GalleryContext);
  const client = thread ? threadClient(thread.threadId) : null;
  // The daemon's 256 px preview fills the frame; an SVG has none and is
  // drawn from the original, still only ever through <img>.
  const { url, error } = useBlobUrl(blob.id, { thumbnail: blob.has_thumbnail, client });
  const node = useRef<HTMLButtonElement | null>(null);
  const key = useId();

  useEffect(
    () => gallery?.register(key, { node, image: blobAsAttachment(blob) }),
    [gallery, key, blob],
  );

  if (error) return <ImageFallback name={blob.name} reason={t("messageImage.failed")} />;
  return (
    <Tip lazy label={label}>
      <button
        ref={node}
        type="button"
        className="md-img-frame"
        aria-label={t("attachments.open", { name: label })}
        onClick={() => gallery?.open(key)}
      >
        {url ? (
          <img src={url} alt={label} draggable={false} />
        ) : (
          <span className="q-skel-wait md-img-skel" aria-hidden>
            <Skeleton shape="block" className="size-full rounded-none" />
          </span>
        )}
      </button>
    </Tip>
  );
}

/**
 * `![alt](path)` in an agent's message. A web image keeps today's plain
 * `<img>`; a local path is loaded through the thread's daemon.
 */
export function MessageImage({ src, alt }: { src: string | undefined; alt: string | undefined }) {
  const { t } = useTranslation("thread");
  const thread = useContext(MessageThreadContext);
  const ref = parseLocalRef(src);
  const path = ref && src ? destinationForDaemon(src) : null;
  const state = useResolvedImage(thread, path);
  const name = ref ? fileBasename(ref.path) : (src ?? "");
  const label = alt?.trim() || name;

  if (!ref || !thread) {
    if (src && /^(https?:)?\/\//i.test(src)) return <img src={src} alt={alt ?? ""} />;
    return <ImageFallback name={label} />;
  }
  if (state === "loading") {
    return (
      <span className="md-img-frame" role="img" aria-label={t("attachments.loading", { name })}>
        <span className="q-skel-wait md-img-skel" aria-hidden>
          <Skeleton shape="block" className="size-full rounded-none" />
        </span>
      </span>
    );
  }
  if (state === "failed" || state.state === "unavailable") {
    return <ImageFallback name={name} reason={unavailableText(state)} />;
  }
  return <ReadyImage blob={state.blob} label={label} />;
}

function textOf(children: ReactNode): string {
  if (typeof children === "string" || typeof children === "number") return String(children);
  if (Array.isArray(children)) return children.map(textOf).join("");
  if (children && typeof children === "object" && "props" in children) {
    return textOf((children as { props: { children?: ReactNode } }).props.children);
  }
  return "";
}

/** Whether a link in a thread message names a local file. */
export function isFileReference(href: string | undefined): boolean {
  return parseFileRef(href) !== null;
}

/**
 * `[text](path:line)` in an agent's message: the file's icon and name, inline
 * with the sentence. Activating it opens the file in rein: the IDE at the
 * line, Preview for a page, the viewer for an image. A file outside the
 * thread's workspace cannot be opened here, so its path is copied instead.
 * It is not a URL, so no click (modified or not) reaches the browser.
 */
export function FileReference({ href, children }: { href: string; children: ReactNode }) {
  const ref = parseFileRef(href) as LocalRef;
  const image = isImagePath(ref.path) && !ref.path.startsWith("~");
  const Icon = image ? ImageIcon : FileIcon;
  return (
    <Reference file={ref} image={image ? destinationForDaemon(href) : null}>
      <Icon aria-hidden strokeWidth={1.75} />
      {labelIsThePath(textOf(children), ref) ? (
        <span className="md-file-ref-path">
          {fileBasename(ref.path)}
          {positionSuffix(ref)}
        </span>
      ) : (
        children
      )}
    </Reference>
  );
}

/**
 * A path an agent wrote as inline code (`src/http.ts:42`). It keeps the look
 * of code and opens like a {@link FileReference}, but not in the image viewer:
 * the daemon shows an image only when a message shows or links it (ADR-128).
 */
export function CodeFileReference({ text }: { text: string }) {
  const thread = useContext(MessageThreadContext);
  const ref = parseInlineCodeRef(text);
  if (!ref || !thread) return <code>{text}</code>;
  return (
    <Reference file={ref} image={null} code>
      <code>{text}</code>
    </Reference>
  );
}

/** The inline control behind every file reference; `children` is what it reads as. */
function Reference({
  file: ref,
  image,
  code = false,
  children,
}: {
  file: LocalRef;
  /** What the daemon is asked for to show the file in the viewer, for an image. */
  image: string | null;
  code?: boolean;
  children: ReactNode;
}) {
  const { t } = useTranslation("thread");
  const thread = useContext(MessageThreadContext);
  const gallery = useContext(GalleryContext);
  const isPhone = useIsPhone();
  const relative = thread ? workspaceRelative(ref, thread.workspace) : null;
  const fullPath = `${ref.path}${positionSuffix(ref)}`;
  const outside = relative === null && image === null;

  const activate = () => {
    if (!thread) return;
    if (image !== null) {
      const isLatest = noteOpening();
      void resolveMessageImage(thread.threadId, image)
        .then((answer) => {
          if (answer.state === "ready") {
            if (isLatest()) gallery?.openOne(blobAsAttachment(answer.blob));
          } else pushToast({ title: answer.name, description: unavailableText(answer) });
        })
        .catch(() =>
          pushToast({ title: fileBasename(ref.path), description: unavailableText("failed") }),
        );
      return;
    }
    const copy = (description: string) =>
      void navigator.clipboard
        ?.writeText(ref.path)
        .then(() => pushToast({ title: t("fileRef.copied"), description }));
    if (relative === null) {
      copy(ref.path);
      return;
    }
    // A page opens in Preview everywhere. The phone has no editor, so a
    // Markdown file opens in Preview there and anything else copies its path.
    if (isHtmlPath(relative) || (isPhone && isMarkdownPath(relative))) {
      noteOpening();
      openPreview(relative, thread.threadId);
      return;
    }
    if (isPhone) {
      copy(t("fileRef.phone"));
      return;
    }
    noteOpening();
    openInIde(relative, ref.line ?? null);
  };

  const tip = outside ? t("fileRef.outside", { path: fullPath }) : fullPath;

  return (
    // Inside a sentence: the trigger and its popup are spans, never a <div>
    // inside the paragraph.
    <Tooltip type="description">
      <TooltipTrigger
        render={
          // biome-ignore lint/a11y/useSemanticElements: an <a> would hand the browser a URL to open (middle-click, "Open in new tab"), and a <button> cannot wrap across lines inside a sentence.
          <span
            role="link"
            tabIndex={0}
            className="md-file-ref"
            data-outside={outside ? "" : undefined}
            data-code={code ? "" : undefined}
            onClick={(event: MouseEvent) => {
              event.preventDefault();
              if (event.button !== 0) return;
              // Dragging over a path to select it ends in a click too.
              if (code && window.getSelection()?.isCollapsed === false) return;
              activate();
            }}
            onAuxClick={(event: MouseEvent) => event.preventDefault()}
            onKeyDown={(event: KeyboardEvent) => {
              if (event.key !== "Enter") return;
              event.preventDefault();
              activate();
            }}
          >
            {children}
          </span>
        }
      />
      <TooltipContent side="top" render={<span />}>
        <span className="min-w-0 break-all">{tip}</span>
      </TooltipContent>
    </Tooltip>
  );
}
