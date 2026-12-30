import {
  MoveUpRightIcon,
  PencilIcon,
  Redo2Icon,
  SquareIcon,
  TypeIcon,
  Undo2Icon,
} from "lucide-react";
import { memo, type PointerEvent, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Tip } from "@/components/ui/tooltip";
import { isApplePlatform } from "@/lib/keybindings";
import { cn } from "@/lib/utils";

import {
  ANNOTATION_COLORS,
  type AnnotationColorId,
  type AnnotationTool,
  addMark,
  arrowPath,
  flattenImage,
  growPenPath,
  isMeaningful,
  LABEL_SCREEN_SIZE,
  labelOutline,
  type Mark,
  type Point,
  penPath,
  rectBox,
  redoMarks,
  STROKE_SCREEN_WIDTH,
  startHistory,
  undoMarks,
} from "./annotation";
import { MAX_ATTACHMENT_BYTES } from "./chunker";
import { formatBytes } from "./upload";
import { replaceAttachmentFile } from "./use-attachments";

const TOOLS: { id: AnnotationTool; icon: typeof PencilIcon }[] = [
  { id: "pen", icon: PencilIcon },
  { id: "arrow", icon: MoveUpRightIcon },
  { id: "rect", icon: SquareIcon },
  { id: "text", icon: TypeIcon },
];

/** One mark. `path` is a pen stroke's path data when it is known already. */
const MarkShape = memo(function MarkShape({
  mark,
  path,
}: {
  mark: Mark;
  path?: string | undefined;
}) {
  if (mark.kind === "text") {
    return (
      <text
        x={mark.at.x}
        y={mark.at.y}
        dominantBaseline="hanging"
        fill={mark.color}
        stroke={labelOutline(mark.color)}
        strokeWidth={mark.size / 6}
        fontSize={mark.size}
        fontWeight={600}
        fontFamily="system-ui, -apple-system, sans-serif"
        style={{ paintOrder: "stroke", whiteSpace: "pre" }}
      >
        {mark.text}
      </text>
    );
  }
  if (mark.kind === "rect") {
    const box = rectBox(mark.from, mark.to);
    return <rect {...box} stroke={mark.color} strokeWidth={mark.width} fill="none" />;
  }
  const d =
    path ??
    (mark.kind === "pen" ? penPath(mark.points) : arrowPath(mark.from, mark.to, mark.width));
  return <path d={d} stroke={mark.color} strokeWidth={mark.width} fill="none" />;
});

/**
 * The mark under the pointer. A pen stroke's points are added in place, and
 * its path grows with them, so a long stroke costs no more per move than a
 * short one. `path` is what tells one drawing of it from the next.
 */
type Drawing = { mark: Mark; path?: string };

type TextDraft = { at: Point; size: number; value: string };

/**
 * Draws on an image attachment: pen, arrow, box and text, in a few calm
 * colours, with undo and redo. Save replaces the chip's file with the
 * flattened PNG; the original stays with the chip until it is sent, so the
 * editor reopens on it and Restore puts it back. Cancel changes nothing.
 * Works with a mouse, a pen or a finger.
 */
export function ImageAnnotator({
  itemKey,
  original: opened,
  initialMarks,
  annotated,
  onClose,
}: {
  itemKey: string;
  /** The file as it was picked. */
  original: File;
  initialMarks: Mark[];
  /** Whether the chip holds a drawn-on copy now (Restore is offered). */
  annotated: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation(["composer", "common"]);
  // Kept as opened: the marks are in this image's pixels, and the chip's file
  // may be fitted for its upload meanwhile (`imageFit.ts`).
  const [original] = useState(opened);
  const [history, setHistory] = useState(() => startHistory(initialMarks));
  const [tool, setTool] = useState<AnnotationTool>("pen");
  const [color, setColor] = useState<string>(ANNOTATION_COLORS[0].value);
  const [natural, setNatural] = useState<{ width: number; height: number } | null>(null);
  const drawing = useRef<Drawing | null>(null);
  /** `drawing` as it was last put on screen. */
  const [live, setLive] = useState<Drawing | null>(null);
  const frame = useRef(0);
  const [textDraft, setTextDraft] = useState<TextDraft | null>(null);
  const [saving, setSaving] = useState(false);
  /**
   * Why the last Save did not go through; the editor stays open with every
   * mark, so nothing is lost.
   */
  const [failed, setFailed] = useState<
    { kind: "error" } | { kind: "unreadable" } | { kind: "tooLarge"; size: number } | null
  >(null);
  const pointer = useRef<number | null>(null);
  // Made and revoked in one effect: a memoised URL would be revoked by a
  // StrictMode remount (or any cleanup) while the <img> still points at it.
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    const next = URL.createObjectURL(original);
    setUrl(next);
    return () => URL.revokeObjectURL(next);
  }, [original]);

  const stopFrame = () => {
    cancelAnimationFrame(frame.current);
    frame.current = 0;
  };
  useEffect(() => () => cancelAnimationFrame(frame.current), []);

  const marks = history.present;

  const toImage = (event: PointerEvent<SVGSVGElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    const scale = natural && rect.width > 0 ? natural.width / rect.width : 1;
    return {
      point: {
        x: Math.round((event.clientX - rect.left) * scale * 10) / 10,
        y: Math.round((event.clientY - rect.top) * scale * 10) / 10,
      },
      scale,
    };
  };

  const commitText = (draft: TextDraft | null = textDraft) => {
    setTextDraft(null);
    if (!draft) return;
    const mark: Mark = { kind: "text", color, size: draft.size, at: draft.at, text: draft.value };
    if (isMeaningful(mark)) setHistory((current) => addMark(current, mark));
  };

  const onPointerDown = (event: PointerEvent<SVGSVGElement>) => {
    if (saving || !natural || pointer.current !== null) return;
    if (event.pointerType === "mouse" && event.button !== 0) return;
    event.preventDefault();
    const { point, scale } = toImage(event);
    if (tool === "text") {
      commitText();
      setTextDraft({ at: point, size: Math.round(LABEL_SCREEN_SIZE * scale), value: "" });
      return;
    }
    commitText();
    event.currentTarget.setPointerCapture(event.pointerId);
    pointer.current = event.pointerId;
    const width = Math.max(1, Math.round(STROKE_SCREEN_WIDTH * scale * 10) / 10);
    drawing.current =
      tool === "pen"
        ? { mark: { kind: "pen", color, width, points: [point] }, path: growPenPath("", point) }
        : { mark: { kind: tool, color, width, from: point, to: point } };
    setLive(drawing.current);
  };

  const onPointerMove = (event: PointerEvent<SVGSVGElement>) => {
    const current = drawing.current;
    if (pointer.current !== event.pointerId || !current) return;
    const { point } = toImage(event);
    const { mark } = current;
    if (mark.kind === "pen") {
      mark.points.push(point);
      drawing.current = { mark, path: growPenPath(current.path ?? "", point) };
    } else if (mark.kind !== "text") {
      drawing.current = { mark: { ...mark, to: point } };
    }
    // A pen reports far more often than the screen draws.
    frame.current ||= requestAnimationFrame(() => {
      frame.current = 0;
      setLive(drawing.current);
    });
  };

  const finish = (event: PointerEvent<SVGSVGElement>) => {
    if (pointer.current !== event.pointerId) return;
    pointer.current = null;
    stopFrame();
    const mark = drawing.current?.mark;
    drawing.current = null;
    setLive(null);
    if (mark && event.type !== "pointercancel" && isMeaningful(mark)) {
      setHistory((current) => addMark(current, mark));
    }
  };

  const undo = () => {
    if (textDraft) {
      setTextDraft(null);
      return;
    }
    setHistory(undoMarks);
  };
  const redo = () => setHistory(redoMarks);

  const restore = () => {
    // The chip may have gone (another tab cleared the tray): stay open and
    // say so rather than closing as if the original came back.
    if (!replaceAttachmentFile(itemKey, original, null)) {
      setFailed({ kind: "error" });
      return;
    }
    onClose();
  };

  const save = async () => {
    if (saving) return;
    const pending = textDraft
      ? ({
          kind: "text",
          color,
          size: textDraft.size,
          at: textDraft.at,
          text: textDraft.value,
        } as Mark)
      : null;
    const final = pending && isMeaningful(pending) ? [...marks, pending] : marks;
    setTextDraft(null);
    if (final.length === 0) {
      // Nothing drawn: an untouched image stays as it is, and clearing every
      // mark from a drawn-on one is the same as restoring it.
      if (annotated) restore();
      else onClose();
      return;
    }
    setSaving(true);
    setFailed(null);
    const file = await flattenImage(original, final).catch(() => null);
    if (!file) {
      setSaving(false);
      setFailed({ kind: "error" });
      return;
    }
    // A flattened PNG can be far larger than the photo it came from. One
    // over the limit would make an unsendable chip and lose Restore, so the
    // chip keeps what it has and the marks stay here.
    if (file.size > MAX_ATTACHMENT_BYTES) {
      setSaving(false);
      setFailed({ kind: "tooLarge", size: file.size });
      return;
    }
    if (!replaceAttachmentFile(itemKey, file, { original, marks: final })) {
      setSaving(false);
      setFailed({ kind: "error" });
      return;
    }
    onClose();
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    const mod = isApplePlatform ? event.metaKey : event.ctrlKey;
    if (!mod || event.altKey || event.key.toLowerCase() !== "z") return;
    if (event.target instanceof HTMLInputElement) return;
    event.preventDefault();
    if (event.shiftKey) redo();
    else undo();
  };

  const colorName = (id: AnnotationColorId) => t(`composer:attachments.annotate.colors.${id}`);

  return (
    <Dialog
      open
      presentation="dialog"
      onOpenChange={(open) => {
        if (!open && !saving) onClose();
      }}
    >
      <DialogContent size="xl" onKeyDown={onKeyDown}>
        <DialogHeader>
          <DialogTitle>{t("composer:attachments.annotate.title")}</DialogTitle>
          <DialogDescription className="truncate">{original.name}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <SegmentedControl
              aria-label={t("composer:attachments.annotate.tools")}
              value={tool}
              onValueChange={(value) => {
                const next = TOOLS.find((candidate) => candidate.id === value);
                if (!next) return;
                commitText();
                setTool(next.id);
              }}
            >
              {TOOLS.map(({ id, icon: Icon }) => (
                <SegmentedControlItem
                  key={id}
                  value={id}
                  aria-label={t(`composer:attachments.annotate.tool.${id}`)}
                >
                  <Icon className="size-4" strokeWidth={1.75} aria-hidden />
                  <span className="max-sm:sr-only">
                    {t(`composer:attachments.annotate.tool.${id}`)}
                  </span>
                </SegmentedControlItem>
              ))}
            </SegmentedControl>
            <fieldset
              aria-label={t("composer:attachments.annotate.color")}
              className="m-0 flex min-w-0 items-center gap-0.5 border-0 p-0"
            >
              {ANNOTATION_COLORS.map((swatch) => (
                <Tip key={swatch.id} lazy label={colorName(swatch.id)}>
                  <button
                    type="button"
                    aria-pressed={color === swatch.value}
                    aria-label={colorName(swatch.id)}
                    onClick={() => setColor(swatch.value)}
                    className={cn(
                      "flex size-8 items-center justify-center rounded-md transition-colors duration-micro hover:bg-fill focus-visible:ring-2 focus-visible:ring-focus focus-visible:outline-none sm:size-7",
                      color === swatch.value && "bg-fill-2",
                    )}
                  >
                    <span
                      className="size-4 rounded-full ring-1 ring-black/15 ring-inset dark:ring-white/25"
                      style={{ background: swatch.value }}
                    />
                  </button>
                </Tip>
              ))}
            </fieldset>
            <span className="grow" />
            <Tip label={t("composer:attachments.annotate.undo")}>
              <button
                type="button"
                className="q-ibtn"
                onClick={undo}
                disabled={saving || (history.past.length === 0 && !textDraft)}
                aria-label={t("composer:attachments.annotate.undo")}
              >
                <Undo2Icon className="q-icon" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
            <Tip label={t("composer:attachments.annotate.redo")}>
              <button
                type="button"
                className="q-ibtn"
                onClick={redo}
                disabled={saving || history.future.length === 0}
                aria-label={t("composer:attachments.annotate.redo")}
              >
                <Redo2Icon className="q-icon" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          </div>
          <div className="flex justify-center rounded-lg bg-fill p-2">
            <div className="relative inline-block max-w-full">
              <img
                src={url ?? undefined}
                alt=""
                draggable={false}
                className="block max-h-[min(62dvh,640px)] max-w-full select-none rounded-md"
                // Its small copy may have opened where the whole of it does not.
                onError={() => setFailed({ kind: "unreadable" })}
                onLoad={(event) =>
                  setNatural({
                    width: event.currentTarget.naturalWidth,
                    height: event.currentTarget.naturalHeight,
                  })
                }
              />
              {natural ? (
                <svg
                  viewBox={`0 0 ${natural.width} ${natural.height}`}
                  preserveAspectRatio="none"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  role="img"
                  aria-label={t("composer:attachments.annotate.surface", { name: original.name })}
                  className={cn(
                    "absolute inset-0 size-full touch-none rounded-md",
                    tool === "text" ? "cursor-text" : "cursor-crosshair",
                  )}
                  onPointerDown={onPointerDown}
                  onPointerMove={onPointerMove}
                  onPointerUp={finish}
                  onPointerCancel={finish}
                >
                  {marks.map((mark, index) => (
                    // Marks never reorder; an index is a stable key here.
                    // biome-ignore lint/suspicious/noArrayIndexKey: append-only list
                    <MarkShape key={index} mark={mark} />
                  ))}
                  {live ? <MarkShape mark={live.mark} path={live.path} /> : null}
                  {textDraft?.value ? (
                    <MarkShape
                      mark={{
                        kind: "text",
                        color,
                        size: textDraft.size,
                        at: textDraft.at,
                        text: textDraft.value,
                      }}
                    />
                  ) : null}
                </svg>
              ) : null}
              {textDraft && natural ? (
                <input
                  autoFocus
                  aria-label={t("composer:attachments.annotate.textLabel")}
                  placeholder={t("composer:attachments.annotate.textPlaceholder")}
                  value={textDraft.value}
                  onChange={(event) => setTextDraft({ ...textDraft, value: event.target.value })}
                  onKeyDown={(event) => {
                    if (event.nativeEvent.isComposing) return;
                    if (event.key === "Enter") {
                      event.preventDefault();
                      commitText();
                    } else if (event.key === "Escape") {
                      event.preventDefault();
                      event.stopPropagation();
                      setTextDraft(null);
                    }
                  }}
                  className="absolute h-8 w-44 rounded-md border border-border bg-popover px-2 text-sm text-popover-foreground shadow-modal focus-visible:ring-2 focus-visible:ring-focus focus-visible:outline-none"
                  style={{
                    left: `clamp(0px, ${(textDraft.at.x / natural.width) * 100}%, calc(100% - 11rem))`,
                    top:
                      textDraft.at.y > natural.height / 2
                        ? `max(0px, calc(${(textDraft.at.y / natural.height) * 100}% - 2.5rem))`
                        : `calc(${(textDraft.at.y / natural.height) * 100}% + 2rem)`,
                  }}
                />
              ) : null}
            </div>
          </div>
          {failed ? (
            <p role="alert" className="text-small text-danger">
              {failed.kind === "tooLarge"
                ? t("composer:attachments.annotate.tooLarge", {
                    size: formatBytes(failed.size),
                    limit: formatBytes(MAX_ATTACHMENT_BYTES),
                  })
                : t(
                    failed.kind === "unreadable"
                      ? "composer:attachments.annotate.unreadable"
                      : "composer:attachments.annotate.saveFailed",
                  )}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          {annotated ? (
            <button
              type="button"
              className="q-btn ghost mr-auto"
              onClick={restore}
              disabled={saving}
            >
              {t("composer:attachments.annotate.restore")}
            </button>
          ) : null}
          <button type="button" className="q-btn ghost" onClick={onClose} disabled={saving}>
            {t("common:cancel")}
          </button>
          <button
            type="button"
            className="q-btn primary"
            onClick={() => void save()}
            disabled={saving}
          >
            {t("common:save")}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
