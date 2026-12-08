import { CheckIcon, CopyIcon, QuoteIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";
import { citeIntoComposer } from "@/features/composer/cite";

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

/** The element a node belongs to that may be quoted (a reply or a plan). */
function citeSource(node: Node | null): HTMLElement | null {
  const element = node instanceof HTMLElement ? node : (node?.parentElement ?? null);
  return element?.closest<HTMLElement>("[data-cite-source]") ?? null;
}

type Anchor = { text: string; top: number; left: number };

/** Where the action sits: just under the selection's end, kept on screen. */
function anchorFor(range: Range): { top: number; left: number } | null {
  const rects = Array.from(range.getClientRects()).filter((rect) => rect.width > 0);
  const last = rects.at(-1) ?? range.getBoundingClientRect();
  if (!last || (last.width === 0 && last.height === 0)) return null;
  const width = 170;
  const left = Math.max(8, Math.min(last.right - width / 2, window.innerWidth - width - 8));
  const below = last.bottom + 6;
  const top = below + 32 > window.innerHeight ? Math.max(8, last.top - 38) : below;
  return { top, left };
}

/**
 * "Quote in composer" (T3's "Cite in composer"): selecting text in one of
 * the agent's replies or plans in `container` offers a small action that adds
 * it to this thread's composer as a quote, with the caret after it.
 * `container` is the thread pane; only selections inside it count.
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

  const read = useCallback(() => {
    const selection = window.getSelection();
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
    const at = anchorFor(selection.getRangeAt(0));
    setAnchor(text.trim() && at ? { text, ...at } : null);
  }, [container]);

  useEffect(() => {
    if (!container) return;
    // Mouse selections settle on mouseup; keyboard ones on keyup.
    const onUp = () => requestAnimationFrame(read);
    const onChange = () => {
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed) setAnchor(null);
    };
    const hide = () => setAnchor(null);
    document.addEventListener("mouseup", onUp);
    document.addEventListener("keyup", onUp);
    document.addEventListener("selectionchange", onChange);
    // Scroll does not bubble; the capture phase sees the stream's own scroll.
    container.addEventListener("scroll", hide, { capture: true, passive: true });
    window.addEventListener("resize", hide);
    return () => {
      document.removeEventListener("mouseup", onUp);
      document.removeEventListener("keyup", onUp);
      document.removeEventListener("selectionchange", onChange);
      container.removeEventListener("scroll", hide, { capture: true });
      window.removeEventListener("resize", hide);
    };
  }, [container, read]);

  if (!anchor) return null;
  return (
    <button
      type="button"
      className="q-cite"
      style={{ top: anchor.top, left: anchor.left }}
      // Keep the selection: a mousedown on a button would otherwise clear it.
      onMouseDown={(event) => event.preventDefault()}
      onClick={() => {
        if (citeIntoComposer(threadId, anchor.text)) window.getSelection()?.removeAllRanges();
        setAnchor(null);
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") setAnchor(null);
      }}
    >
      <QuoteIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {t("message.quote")}
    </button>
  );
}
