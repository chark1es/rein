import { CheckIcon, CopyIcon, QuoteIcon, Share2Icon, ShareIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";
import { citeIntoComposer } from "@/features/composer/cite";
import { deviceAlertsPlatform } from "@/lib/platform/push";
import { shareRoute, shareText } from "@/lib/platform/share";
import { pushToast } from "@/lib/toast";

/** How long "Copied" shows before the button returns to Copy. */
const COPIED_MS = 1_400;

/**
 * Copies one message's Markdown source (T3's `MessageCopyButton`). Quiet
 * until the message is hovered or the button has focus.
 */
export function MessageCopyButton({ text }: { text: string }) {
  const { t } = useTranslation("thread");
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  const copy = () => {
    const write = navigator.clipboard?.writeText(text);
    if (!write) return;
    void write
      .then(() => {
        setCopied(true);
        if (timer.current) clearTimeout(timer.current);
        timer.current = setTimeout(() => setCopied(false), COPIED_MS);
      })
      .catch(() => undefined);
  };
  const label = copied ? t("message.copied") : t("message.copy");
  return (
    <Tip label={label}>
      <button
        type="button"
        className="q-msg-act"
        aria-label={label}
        data-copied={copied ? "" : undefined}
        onClick={copy}
      >
        {copied ? (
          <CheckIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
        ) : (
          <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        )}
      </button>
    </Tip>
  );
}

/**
 * Shares a turn's final reply through the system share sheet (ADR-118). Only
 * where this device has one: the phone apps, and a browser on a touch-first
 * device. The icon is the platform's own: iOS's box and arrow, elsewhere the
 * three joined dots.
 */
export function MessageShareButton({ text, title }: { text: string; title?: string | undefined }) {
  const { t } = useTranslation("thread");
  const [busy, setBusy] = useState(false);
  if (shareRoute() === null) return null;
  const share = async () => {
    if (busy) return;
    setBusy(true);
    try {
      if ((await shareText(text, title)) === "failed") {
        pushToast({ variant: "error", title: t("message.shareFailed") });
      }
    } finally {
      setBusy(false);
    }
  };
  const Icon =
    deviceAlertsPlatform() === "ios" || /iPhone|iPad/.test(navigator.userAgent)
      ? ShareIcon
      : Share2Icon;
  return (
    <Tip label={t("message.share")}>
      <button
        type="button"
        className="q-msg-act"
        aria-label={t("message.share")}
        aria-busy={busy || undefined}
        onClick={() => void share()}
      >
        <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </button>
    </Tip>
  );
}

/** The element a node belongs to that may be quoted (a reply or a plan). */
function citeSource(node: Node | null): HTMLElement | null {
  const element = node instanceof HTMLElement ? node : (node?.parentElement ?? null);
  return element?.closest<HTMLElement>("[data-cite-source]") ?? null;
}

type Anchor = { text: string; top: number; left: number; touch: boolean };

/** How long a touch selection must hold still before the action shows. */
export const TOUCH_SETTLE_MS = 350;
/**
 * How long a press on Quote that ended waits for its click. A finger that
 * lifts on the action is followed by a click; one that slid off or lifted
 * elsewhere is not, and the press must not keep the action alive after it.
 */
export const PRESS_RELEASE_MS = 120;

/**
 * Where the action sits: just under the selection's end, kept on screen. On
 * touch it drops further, below the selection handles, because the system's
 * own Copy menu sits above the selection; with no room below it goes above
 * the selection's first line, clear of that menu.
 */
function anchorFor(range: Range, touch: boolean): { top: number; left: number } | null {
  const rects = Array.from(range.getClientRects()).filter((rect) => rect.width > 0);
  const first = rects[0] ?? range.getBoundingClientRect();
  const last = rects.at(-1) ?? range.getBoundingClientRect();
  if (!last || (last.width === 0 && last.height === 0)) return null;
  const width = touch ? 200 : 170;
  const height = touch ? 40 : 28;
  const gap = touch ? 30 : 6;
  const left = Math.max(8, Math.min(last.right - width / 2, window.innerWidth - width - 8));
  const below = last.bottom + gap;
  if (below + height + 8 <= window.innerHeight) return { top: below, left };
  const above = (first?.top ?? last.top) - height - (touch ? 56 : 10);
  return { top: Math.max(8, above), left };
}

/** Whether the selection's end is in the view of the scroller that moved it. */
function inView(range: Range, scroller: Element): boolean {
  const rects = Array.from(range.getClientRects()).filter((rect) => rect.width > 0);
  const last = rects.at(-1) ?? range.getBoundingClientRect();
  const view = scroller.getBoundingClientRect();
  return last.bottom > view.top && last.top < view.bottom;
}

/**
 * "Quote in composer" (T3's "Cite in composer"): selecting text in one of
 * the agent's replies or plans in `container` offers a small action that adds
 * it to this thread's composer as a quote, with the caret after it, ready for
 * the person's comment. `container` is the thread pane; only selections
 * inside it count.
 *
 * A mouse or keyboard selection settles on mouseup or keyup. A touch
 * selection is made with the system's handles, which send no mouseup, so on
 * touch the action follows `selectionchange` once the selection has held
 * still for {@link TOUCH_SETTLE_MS} (ADR-118).
 */
export function ThreadCite({
  threadId,
  container,
}: {
  threadId: string;
  container: HTMLElement | null;
}) {
  const { t } = useTranslation("thread");
  const [anchor, setAnchor] = useState<Anchor | null>(null);
  // The last pointer that touched the page: a finger, or a mouse or pen.
  const touch = useRef(false);
  // The action goes with the selection now on the page: a scroll moves it,
  // hides it once its words leave the view and brings it back with them.
  const offered = useRef(false);
  // A press on the action itself: the tap may collapse the selection first.
  const pressing = useRef(false);
  const release = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clearRelease = useCallback(() => {
    if (release.current) clearTimeout(release.current);
    release.current = null;
  }, []);
  useEffect(() => clearRelease, [clearRelease]);
  // The press is over: a selection that went while it lasted takes the
  // action with it, so it can never quote text that is no longer selected.
  const endPress = useCallback(() => {
    clearRelease();
    if (!pressing.current) return;
    pressing.current = false;
    const selection = window.getSelection();
    if (!selection || selection.isCollapsed) setAnchor(null);
  }, [clearRelease]);
  // The finger lifted or left the action: give a click a moment to arrive.
  const releasePress = useCallback(() => {
    if (!pressing.current || release.current) return;
    release.current = setTimeout(endPress, PRESS_RELEASE_MS);
  }, [endPress]);

  const read = useCallback(() => {
    const selection = window.getSelection();
    offered.current = false;
    if (!container || !selection || selection.isCollapsed || selection.rangeCount === 0) {
      setAnchor(null);
      return;
    }
    const source = citeSource(selection.anchorNode);
    // Only a selection inside one reply: one spanning the person's own
    // messages or tool output is not something the agent said.
    if (!source || source !== citeSource(selection.focusNode) || !container.contains(source)) {
      setAnchor(null);
      return;
    }
    const text = selection.toString();
    const at = anchorFor(selection.getRangeAt(0), touch.current);
    offered.current = Boolean(text.trim() && at);
    setAnchor(text.trim() && at ? { text, ...at, touch: touch.current } : null);
  }, [container]);

  useEffect(() => {
    if (!container) return;
    let settle: ReturnType<typeof setTimeout> | null = null;
    const clearSettle = () => {
      if (settle) clearTimeout(settle);
      settle = null;
    };
    const onPointer = (event: PointerEvent) => {
      touch.current = event.pointerType === "touch" || event.pointerType === "pen";
    };
    // Mouse selections settle on mouseup; keyboard ones on keyup.
    const onUp = () => {
      if (touch.current) return;
      requestAnimationFrame(read);
    };
    const onKeyUp = () => {
      touch.current = false;
      requestAnimationFrame(read);
    };
    // Hide, and on touch show again where the selection is once it holds
    // still for a moment.
    const rearm = () => {
      setAnchor(null);
      clearSettle();
      if (!touch.current) return;
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed) return;
      settle = setTimeout(() => {
        settle = null;
        read();
      }, TOUCH_SETTLE_MS);
    };
    const onChange = () => {
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed) {
        clearSettle();
        offered.current = false;
        if (!pressing.current) setAnchor(null);
        return;
      }
      // A handle is moving: hide until it stops, then show at the new end.
      if (touch.current) rearm();
    };
    // A scroll that moves the selection takes the action with it: a mouse
    // selection's follows until its words leave the view, a touch selection's
    // comes back where the text came to rest. Another scroller (a running
    // tool's output) moves neither.
    let moved = 0;
    const onScroll = (event: Event) => {
      const scroller = event.target;
      const selection = window.getSelection();
      if (!(scroller instanceof Element) || !selection || selection.rangeCount === 0) return;
      const range = selection.getRangeAt(0);
      if (selection.isCollapsed || !scroller.contains(range.commonAncestorContainer)) return;
      if (touch.current) {
        rearm();
        return;
      }
      if (!offered.current) return;
      cancelAnimationFrame(moved);
      moved = requestAnimationFrame(() => {
        if (inView(range, scroller)) read();
        else setAnchor(null);
      });
    };
    document.addEventListener("pointerdown", onPointer, { capture: true, passive: true });
    document.addEventListener("mouseup", onUp);
    document.addEventListener("keyup", onKeyUp);
    document.addEventListener("selectionchange", onChange);
    // Scroll does not bubble; the capture phase sees the stream's own scroll.
    container.addEventListener("scroll", onScroll, { capture: true, passive: true });
    window.addEventListener("resize", rearm);
    return () => {
      clearSettle();
      cancelAnimationFrame(moved);
      document.removeEventListener("pointerdown", onPointer, { capture: true });
      document.removeEventListener("mouseup", onUp);
      document.removeEventListener("keyup", onKeyUp);
      document.removeEventListener("selectionchange", onChange);
      container.removeEventListener("scroll", onScroll, { capture: true });
      window.removeEventListener("resize", rearm);
    };
  }, [container, read]);

  if (!anchor) return null;
  return (
    <button
      type="button"
      className="q-cite"
      data-touch={anchor.touch ? "" : undefined}
      style={{ top: anchor.top, left: anchor.left }}
      // Keep the selection: a press on a button would otherwise clear it,
      // and on touch the tap may clear it anyway, so the text is kept here.
      onPointerDown={(event) => {
        event.preventDefault();
        clearRelease();
        pressing.current = true;
      }}
      onPointerUp={releasePress}
      onPointerLeave={releasePress}
      onLostPointerCapture={releasePress}
      onPointerCancel={endPress}
      onMouseDown={(event) => event.preventDefault()}
      onClick={() => {
        clearRelease();
        pressing.current = false;
        if (citeIntoComposer(threadId, anchor.text)) window.getSelection()?.removeAllRanges();
        setAnchor(null);
      }}
      onKeyDown={(event) => {
        if (event.key !== "Escape") return;
        offered.current = false;
        setAnchor(null);
      }}
    >
      <QuoteIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {t("message.quote")}
    </button>
  );
}
