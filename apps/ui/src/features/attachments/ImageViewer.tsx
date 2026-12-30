import "@/styles/imageViewer.css";

import {
  ChevronLeftIcon,
  ChevronRightIcon,
  DownloadIcon,
  Share2Icon,
  ShareIcon,
  XIcon,
} from "lucide-react";
import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import type { Attachment } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { canShareFiles, shareFile } from "@/lib/platform/share";
import { getClient, pushToast } from "@/lib/store/appStore";
import { cachedBlob } from "./blobCache";
import { saveBlob } from "./download";
import { attachmentKey } from "./keys";
import { formatBytes } from "./upload";
import { useBlobUrl } from "./use-blob";
import {
  clampView,
  type DragAxis,
  dismissOpacity,
  doubleTapView,
  dragAxis,
  fitSize,
  IDENTITY,
  isDoubleTap,
  type Point,
  pinchView,
  resistPage,
  type Size,
  settleDismiss,
  settlePage,
  type View,
  wheelView,
} from "./zoom";

/**
 * One image of the gallery. Every slide shows the daemon's 256 px thumbnail,
 * so a swipe finds its neighbours already drawn; only the open slide asks for
 * the original. A blob can be 50 MiB, and three decoded at full size at once
 * is what gets an iPhone's webview killed for memory.
 */
function Slide({
  attachment,
  offset,
  dx,
  view,
  animate,
  imageRef,
  client,
}: {
  attachment: Attachment;
  /** Place in the strip relative to the open image: -1, 0 or 1. */
  offset: number;
  dx: number;
  view: View;
  animate: boolean;
  imageRef?: (node: HTMLImageElement | null) => void;
  client?: ReinClient | null | undefined;
}) {
  const { t } = useTranslation("thread");
  const active = offset === 0;
  const preview = useBlobUrl(attachment.id, { thumbnail: true, client });
  // Off for a neighbour: leaving the open slot drops the original's memory.
  const full = useBlobUrl(attachment.id, { enabled: active, client });
  // The original once it is here, the thumbnail (scaled up) until then. A
  // neighbour shows only its thumbnail, or nothing if the daemon made none.
  const url = active ? (full.url ?? preview.url) : preview.url;
  const error = active && !full.loading ? full.error : null;
  let body: ReactNode;
  if (error) {
    body = (
      <p className="max-w-[42ch] px-6 text-center text-sm text-[var(--viewer-fg-2)]">
        {t("attachments.previewFailed", { message: error })}
      </p>
    );
  } else if (!url) {
    // Only the open image names its load, so the status is not read three times.
    body = active ? (
      <LoadingState
        label={t("attachments.loading", { name: attachment.name })}
        className="w-full max-w-[560px] px-4"
      >
        <Skeleton shape="block" className="aspect-[4/3] w-full rounded-lg opacity-40" />
      </LoadingState>
    ) : null;
  } else {
    body = (
      <img
        ref={active ? imageRef : undefined}
        src={url}
        alt={attachment.name}
        draggable={false}
        className="q-viewer-img"
        style={
          active
            ? { transform: `translate3d(${view.x}px, ${view.y}px, 0) scale(${view.scale})` }
            : undefined
        }
        data-animate={animate ? "" : undefined}
        aria-busy={active && !full.url ? true : undefined}
      />
    );
  }
  return (
    <div
      className="q-viewer-slide"
      aria-hidden={active ? undefined : true}
      data-animate={animate ? "" : undefined}
      style={{ transform: `translate3d(calc(${offset * 100}% + ${dx}px), 0, 0)` }}
    >
      {body}
    </div>
  );
}

/**
 * Takes the open image out of rein: the share sheet where the device has one
 * (it offers Save Image, and the phone apps cannot download), a download
 * elsewhere (ADR-260).
 */
function SaveButton({
  attachment,
  client,
}: {
  attachment: Attachment;
  client: ReinClient | null | undefined;
}) {
  const { t } = useTranslation("thread");
  const [busy, setBusy] = useState(false);
  const share = canShareFiles();
  const { name } = attachment;
  const run = async () => {
    if (busy) return;
    setBusy(true);
    const source = client ?? getClient();
    try {
      if (share) {
        const blob = await cachedBlob(source, attachment.id);
        const file = new File([blob], name, { type: blob.type || attachment.mime });
        if ((await shareFile(file)) === "failed") {
          pushToast({ variant: "error", title: t("attachments.shareFailed", { name }) });
        }
      } else {
        await saveBlob(source, attachment.id, name);
      }
    } catch (error) {
      pushToast({
        variant: "error",
        title: t(share ? "attachments.shareFailed" : "attachments.downloadFailed", { name }),
        description: t("attachments.downloadHint", {
          message: error instanceof Error ? error.message : t("attachments.notSent"),
        }),
      });
    } finally {
      setBusy(false);
    }
  };
  const Icon = !share
    ? DownloadIcon
    : /iPhone|iPad/.test(navigator.userAgent)
      ? ShareIcon
      : Share2Icon;
  return (
    <button
      type="button"
      className="q-viewer-btn"
      aria-label={t(share ? "attachments.share" : "attachments.download", { name })}
      disabled={busy}
      onClick={() => void run()}
    >
      <Icon className="size-5" strokeWidth={1.75} aria-hidden />
    </button>
  );
}

type Gesture =
  | {
      kind: "drag";
      start: Point;
      from: View;
      axis: DragAxis;
      last: { at: number; point: Point };
      velocity: Point;
    }
  | { kind: "pinch"; from: View; points: [Point, Point] };

/**
 * A full-screen viewer for a message's images (ADR-118): pinch or double-tap
 * to zoom, drag to pan a zoomed image, swipe sideways between images and
 * swipe down to close. A trackpad pinch or Ctrl+wheel zooms on the desktop,
 * double-click zooms, and the arrow buttons and keys move between images.
 */
export function ImageViewer({
  images,
  index,
  onIndexChange,
  onClose,
  client,
}: {
  images: Attachment[];
  index: number;
  onIndexChange: (index: number) => void;
  onClose: () => void;
  /** The computer that holds the images; the one in front when omitted. */
  client?: ReinClient | null | undefined;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const current = images[index];
  const count = images.length;
  const stage = useRef<HTMLDivElement>(null);
  const image = useRef<HTMLImageElement | null>(null);
  const pointers = useRef(new Map<number, Point>());
  const gesture = useRef<Gesture | null>(null);
  const lastTap = useRef<{ at: number; point: Point } | null>(null);
  const [view, setView] = useState<View>(IDENTITY);
  const [drag, setDrag] = useState({ dx: 0, dy: 0 });
  const [animate, setAnimate] = useState(false);
  const viewRef = useRef(view);
  viewRef.current = view;

  // A new image starts fitted, and a tap on the old one cannot pair with the
  // first tap on it into a double-tap zoom. This covers a page the parent
  // moves as well as one `go` moves.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset on a page change only.
  useEffect(() => {
    setView(IDENTITY);
    lastTap.current = null;
  }, [index]);

  const go = useCallback(
    (step: -1 | 1) => {
      const next = index + step;
      if (next < 0 || next >= count) return;
      // Forget the last tap now, before the effect above runs on the new
      // index, so nothing in between can pair with it.
      lastTap.current = null;
      setAnimate(true);
      setDrag({ dx: 0, dy: 0 });
      onIndexChange(next);
    },
    [count, index, onIndexChange],
  );

  /** The frame and the open image's fitted size, measured when a gesture needs them. */
  const measure = useCallback((): { frame: Size; fitted: Size } => {
    const rect = stage.current?.getBoundingClientRect();
    const frame = { width: rect?.width ?? 0, height: rect?.height ?? 0 };
    const node = image.current;
    const fitted = node
      ? fitSize({ width: node.naturalWidth, height: node.naturalHeight }, frame)
      : { width: 0, height: 0 };
    return { frame, fitted };
  }, []);

  /** A pointer's position relative to the frame's centre. */
  const local = useCallback((event: { clientX: number; clientY: number }): Point => {
    const rect = stage.current?.getBoundingClientRect();
    if (!rect) return { x: 0, y: 0 };
    return {
      x: event.clientX - rect.left - rect.width / 2,
      y: event.clientY - rect.top - rect.height / 2,
    };
  }, []);

  const startDrag = (point: Point) => {
    gesture.current = {
      kind: "drag",
      start: point,
      from: viewRef.current,
      axis: null,
      last: { at: performance.now(), point },
      velocity: { x: 0, y: 0 },
    };
  };

  const onPointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.pointerType === "mouse" && event.button !== 0) return;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    const point = local(event);
    pointers.current.set(event.pointerId, point);
    setAnimate(false);
    const both = [...pointers.current.values()];
    if (both.length === 2) {
      const [a, b] = both as [Point, Point];
      // A swipe that became a pinch drops its sideways or downward travel.
      setDrag({ dx: 0, dy: 0 });
      gesture.current = { kind: "pinch", from: viewRef.current, points: [a, b] };
    } else if (both.length === 1) {
      startDrag(point);
    }
  };

  const onPointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    if (!pointers.current.has(event.pointerId)) return;
    const point = local(event);
    pointers.current.set(event.pointerId, point);
    const active = gesture.current;
    if (!active) return;
    // The image follows the finger from here, so nothing eases: a pinch that
    // ended with one finger down turned easing on for its settle, and the pan
    // it carries on as would otherwise trail behind the finger.
    setAnimate(false);
    if (active.kind === "pinch") {
      const both = [...pointers.current.values()];
      if (both.length < 2) return;
      setView(pinchView(active.from, active.points, [both[0] as Point, both[1] as Point]));
      return;
    }
    const now = performance.now();
    const elapsed = Math.max(1, now - active.last.at);
    active.velocity = {
      x: (point.x - active.last.point.x) / elapsed,
      y: (point.y - active.last.point.y) / elapsed,
    };
    active.last = { at: now, point };
    const dx = point.x - active.start.x;
    const dy = point.y - active.start.y;
    if (active.from.scale > 1.01) {
      const { fitted, frame } = measure();
      setView(
        clampView(
          { scale: active.from.scale, x: active.from.x + dx, y: active.from.y + dy },
          fitted,
          frame,
        ),
      );
      return;
    }
    active.axis ??= dragAxis(dx, dy);
    if (active.axis === "page") setDrag({ dx: resistPage(dx, index, count), dy: 0 });
    else if (active.axis === "dismiss") setDrag({ dx: 0, dy });
  };

  const onPointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
    if (!pointers.current.delete(event.pointerId)) return;
    const active = gesture.current;
    const { fitted, frame } = measure();
    if (active?.kind === "pinch") {
      const settled = clampView(viewRef.current, fitted, frame);
      setAnimate(true);
      setView(settled);
      // The finger still down carries on as a pan from here.
      const rest = [...pointers.current.values()][0];
      if (rest) startDrag(rest);
      else gesture.current = null;
      return;
    }
    gesture.current = null;
    if (!active || event.type === "pointercancel") {
      setAnimate(true);
      setDrag({ dx: 0, dy: 0 });
      return;
    }
    if (active.axis === "page") {
      const step = settlePage(drag.dx, active.velocity.x, frame.width, index, count);
      setAnimate(true);
      if (step !== 0) go(step);
      else setDrag({ dx: 0, dy: 0 });
      return;
    }
    if (active.axis === "dismiss") {
      if (settleDismiss(drag.dy, active.velocity.y, frame.height)) {
        onClose();
        return;
      }
      setAnimate(true);
      setDrag({ dx: 0, dy: 0 });
      return;
    }
    // A pan of a zoomed image picks no axis; only a still press is a tap.
    const point = local(event);
    if (dragAxis(point.x - active.start.x, point.y - active.start.y) !== null) return;
    // A second tap close by zooms in about it, or back out to fit.
    const now = performance.now();
    if (isDoubleTap(lastTap.current, now, point)) {
      lastTap.current = null;
      setAnimate(true);
      setView(doubleTapView(viewRef.current, point, fitted, frame));
    } else {
      lastTap.current = { at: now, point };
    }
  };

  // A wheel needs a non-passive listener to keep the page from zooming.
  useEffect(() => {
    const node = stage.current;
    if (!node) return;
    const onWheel = (event: WheelEvent) => {
      const zoomed = viewRef.current.scale > 1.01;
      if (!event.ctrlKey && !zoomed) return;
      event.preventDefault();
      const { fitted, frame } = measure();
      setAnimate(false);
      if (event.ctrlKey) {
        setView(wheelView(viewRef.current, event.deltaY * 4, local(event), fitted, frame));
      } else {
        const now = viewRef.current;
        setView(
          clampView(
            { scale: now.scale, x: now.x - event.deltaX, y: now.y - event.deltaY },
            fitted,
            frame,
          ),
        );
      }
    };
    // WebKit's own pinch would zoom the whole page instead of the image.
    const stopGesture = (event: Event) => event.preventDefault();
    node.addEventListener("wheel", onWheel, { passive: false });
    node.addEventListener("gesturestart", stopGesture);
    node.addEventListener("gesturechange", stopGesture);
    return () => {
      node.removeEventListener("wheel", onWheel);
      node.removeEventListener("gesturestart", stopGesture);
      node.removeEventListener("gesturechange", stopGesture);
    };
  }, [local, measure]);

  if (!current) return null;
  const neighbours = [index - 1, index, index + 1].filter((at) => at >= 0 && at < count);
  const fade = dismissOpacity(drag.dy, stage.current?.clientHeight ?? 0);

  return (
    <Dialog open presentation="dialog" onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent
        showCloseButton={false}
        className="q-viewer"
        style={{ "--viewer-fade": fade } as React.CSSProperties}
        onKeyDown={(event) => {
          // Arrow keys move within the viewer, as in any gallery; they are not
          // app shortcuts and never leave it.
          if (event.key === "ArrowLeft") {
            event.preventDefault();
            go(-1);
          } else if (event.key === "ArrowRight") {
            event.preventDefault();
            go(1);
          }
        }}
      >
        <div className="q-viewer-ground" aria-hidden />
        <div className="q-viewer-bar">
          <DialogClose aria-label={t("common:close")} className="q-viewer-btn">
            <XIcon className="size-5" strokeWidth={1.75} aria-hidden />
          </DialogClose>
          <div className="min-w-0 flex-1">
            <DialogTitle className="truncate text-[15px] font-semibold text-[var(--viewer-fg)]">
              {current.name}
            </DialogTitle>
            <DialogDescription className="truncate text-small tabular-nums text-[var(--viewer-fg-2)]">
              {current.mime} · {formatBytes(current.size)}
            </DialogDescription>
          </div>
          <SaveButton key={current.id} attachment={current} client={client} />
        </div>
        <p className="sr-only">{t("thread:attachments.viewerHint")}</p>
        <div
          ref={stage}
          className="q-viewer-stage"
          data-own-drag=""
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
          onPointerCancel={onPointerUp}
          style={{ transform: drag.dy ? `translate3d(0, ${drag.dy}px, 0)` : undefined }}
          data-animate={animate ? "" : undefined}
        >
          {neighbours.map((at) => {
            const attachment = images[at] as Attachment;
            return (
              <Slide
                key={attachmentKey(attachment, at)}
                attachment={attachment}
                offset={at - index}
                dx={drag.dx}
                view={at === index ? view : IDENTITY}
                animate={animate}
                client={client}
                imageRef={(node) => {
                  image.current = node;
                }}
              />
            );
          })}
        </div>
        {count > 1 ? (
          <div className="q-viewer-pager">
            <button
              type="button"
              className="q-viewer-btn"
              aria-label={t("thread:attachments.previous")}
              disabled={index === 0}
              onClick={() => go(-1)}
            >
              <ChevronLeftIcon className="size-5" strokeWidth={1.75} aria-hidden />
            </button>
            <span className="tabular-nums" aria-live="polite">
              {t("thread:attachments.position", { index: index + 1, count })}
            </span>
            <button
              type="button"
              className="q-viewer-btn"
              aria-label={t("thread:attachments.next")}
              disabled={index === count - 1}
              onClick={() => go(1)}
            >
              <ChevronRightIcon className="size-5" strokeWidth={1.75} aria-hidden />
            </button>
          </div>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
