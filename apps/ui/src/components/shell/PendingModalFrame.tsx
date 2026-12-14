import { CircleAlertIcon, RefreshCwIcon, XIcon } from "lucide-react";
import {
  createContext,
  type ReactNode,
  type RefObject,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
} from "react";
import { useTranslation } from "react-i18next";

import { useIsPhone } from "@/hooks/use-media-query";
import { cn } from "@/lib/utils";

const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not(:disabled)",
  "input:not(:disabled)",
  "select:not(:disabled)",
  "textarea:not(:disabled)",
  '[tabindex]:not([tabindex="-1"])',
].join(",");

function focusableInside(container: HTMLElement): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)].filter(
    (element) => element.offsetParent !== null || element.getClientRects().length > 0,
  );
}

/** The frame's own dismissal, so content inside it closes the same way. */
const FrameDismissContext = createContext<(() => void) | null>(null);
const FrameDismiss = FrameDismissContext.Provider;

/**
 * Lightweight, accessible modal frame for lazy dialogs and overlays while
 * their code is still arriving or when their chunk failed to load.
 *
 * Keeps `@ui-sdk` out of the startup bundle while matching `components/ui/dialog`
 * accessibility: named via `aria-labelledby`, focus contained inside the dialog
 * (never reaching the backdrop or the app behind it), Escape handled globally
 * while open, focus returned on close, and bottom-sheet presentation on phone.
 *
 * `opener` is the element that opened the modal, kept by the lazy wrapper for
 * the modal's whole life. Every dismissal (Escape, the backdrop, the header's
 * Close, the error footer's Close) returns focus to it. When the frame gives
 * way to the real dialog or to the error frame, it hands focus back to the
 * opener first, so the next surface records the opener as where focus returns.
 */
export function PendingModalFrame({
  title,
  onClose,
  opener,
  children,
}: {
  title: string;
  onClose: () => void;
  opener?: RefObject<HTMLElement | null> | undefined;
  children: ReactNode;
}) {
  const { t } = useTranslation("common");
  const isPhone = useIsPhone();
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const previousRef = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const dismiss = () => {
    const previous = previousRef.current;
    previousRef.current = null;
    onCloseRef.current();
    if (previous?.isConnected) {
      previous.focus({ preventScroll: true });
    }
  };
  const dismissRef = useRef(dismiss);
  dismissRef.current = dismiss;

  // Runs while the frame's nodes are still in the document, before the next
  // surface mounts and records where focus should return.
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    return () => {
      const previous = previousRef.current;
      if (!previous?.isConnected) return;
      const active = document.activeElement;
      if (!active || active === document.body || dialog?.contains(active)) {
        previous.focus({ preventScroll: true });
      }
    };
  }, []);

  useEffect(() => {
    const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    previousRef.current = opener?.current ?? (active === document.body ? null : active);
    dialogRef.current?.focus({ preventScroll: true });

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        dismissRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const root = dialogRef.current;
      if (!root) return;
      const items = focusableInside(root);
      if (items.length === 0) {
        event.preventDefault();
        root.focus({ preventScroll: true });
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      if (!first || !last) return;
      if (!active || !root.contains(active) || active === root) {
        event.preventDefault();
        (event.shiftKey ? last : first).focus({ preventScroll: true });
        return;
      }
      if (event.shiftKey && active === first) {
        event.preventDefault();
        last.focus({ preventScroll: true });
      } else if (!event.shiftKey && active === last) {
        event.preventDefault();
        first.focus({ preventScroll: true });
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [opener]);

  return (
    <div
      className={cn(
        "fixed inset-0 z-50 flex justify-center",
        isPhone ? "items-end p-0" : "items-center p-4",
      )}
    >
      <div
        aria-hidden="true"
        data-slot="pending-modal-backdrop"
        className="fixed inset-0 bg-scrim/60"
        onClick={dismiss}
      />
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        data-presentation={isPhone ? "sheet" : "dialog"}
        className={cn(
          "relative z-10 flex flex-col overflow-hidden bg-popover text-sm text-popover-foreground shadow-modal outline-none",
          isPhone
            ? "max-h-[92dvh] w-full rounded-t-2xl pb-safe"
            : "w-full max-w-sm rounded-2xl border border-line",
        )}
      >
        {isPhone ? (
          <div
            data-slot="sheet-grabber"
            aria-hidden="true"
            className="flex shrink-0 justify-center pt-2"
          >
            <div className="h-1 w-9 rounded-full bg-line-2" />
          </div>
        ) : null}
        <div className={cn("flex items-start gap-3 px-5 pt-5 pb-3", isPhone && "px-4 pt-3")}>
          <h2 id={titleId} className="m-0 flex-1 text-dialog font-semibold text-foreground">
            {title}
          </h2>
          <button
            type="button"
            aria-label={t("close")}
            className="hit-area relative -mt-1 -me-2 inline-flex size-8 shrink-0 cursor-default items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
            onClick={dismiss}
          >
            <XIcon className="size-4" aria-hidden="true" />
          </button>
        </div>
        <div className={cn("flex flex-col gap-3 px-5 pt-1 pb-5", isPhone && "px-4 pb-4")}>
          <FrameDismiss value={dismiss}>{children}</FrameDismiss>
        </div>
      </div>
    </div>
  );
}

/**
 * Load-error content inside a modal frame, offering both Retry and Close.
 * Close goes through the frame's dismissal, so focus returns to the opener.
 */
export function ModalLoadFailed({
  retry,
  retrying,
  onClose,
}: {
  retry: () => void;
  retrying: boolean;
  onClose?: (() => void) | undefined;
}) {
  const { t } = useTranslation("common");
  const frameDismiss = useContext(FrameDismissContext);
  const close = frameDismiss ?? onClose;
  return (
    <div className="flex flex-col gap-3" role="alert">
      <div className="flex items-start gap-2.5">
        <span className="q-danger mt-0.5 shrink-0">
          <CircleAlertIcon className="q-icon s18" strokeWidth={1.5} aria-hidden />
        </span>
        <div className="flex flex-col gap-1">
          <h3 className="m-0 text-sm font-semibold text-foreground">{t("paneLoadFailed.title")}</h3>
          <p className="m-0 text-xs text-muted-foreground">{t("paneLoadFailed.body")}</p>
        </div>
      </div>
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <button type="button" className="q-btn secondary" onClick={close}>
          {t("close")}
        </button>
        <button type="button" className="q-btn primary" onClick={retry} disabled={retrying}>
          <RefreshCwIcon
            className={cn("q-icon s14", retrying && "q-spin")}
            strokeWidth={1.5}
            aria-hidden
          />
          {t("retry")}
        </button>
      </div>
    </div>
  );
}
