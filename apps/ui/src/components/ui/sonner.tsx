import { CircleAlertIcon, CircleCheckIcon, InfoIcon, TriangleAlertIcon, XIcon } from "lucide-react";
import { useEffect, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { Toaster as Sonner, type ToastClassnames, type ToasterProps } from "sonner";

type ToastIcons = NonNullable<ToasterProps["icons"]>;

import { buttonVariants } from "@/components/ui/button";
import { useIsPhone } from "@/hooks/use-media-query";
import { tabbables } from "@/lib/focus";
import { TOAST_DURATION } from "@/lib/toast";
import { cn } from "@/lib/utils";

type Theme = "light" | "dark";

function subscribeTheme(listener: () => void): () => void {
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}

function documentTheme(): Theme {
  return document.documentElement.classList.contains("dark") ? "dark" : "light";
}

/** The app's resolved theme, which can differ from the system's. */
function useDocumentTheme(): Theme {
  return useSyncExternalStore(subscribeTheme, documentTheme, () => "light");
}

const ICONS: ToastIcons = {
  success: <CircleCheckIcon className="size-4 text-ok" aria-hidden="true" />,
  error: <CircleAlertIcon className="size-4 text-danger" aria-hidden="true" />,
  info: <InfoIcon className="size-4 text-muted-foreground" aria-hidden="true" />,
  warning: <TriangleAlertIcon className="size-4 text-warn" aria-hidden="true" />,
  close: <XIcon className="size-3.5" aria-hidden="true" />,
};

const CLASS_NAMES: ToastClassnames = {
  toast: cn(
    "group/toast flex w-(--width) items-start gap-2.5 rounded-lg border border-border bg-popover py-2.5 pe-10 ps-3 phone:min-h-11 phone:pe-11 font-sans text-sm text-popover-foreground shadow-popup",
    "focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
  ),
  icon: "relative flex h-4.5 w-4 shrink-0 items-center justify-center",
  content: "flex min-w-0 flex-1 flex-col gap-0.5 wrap-anywhere",
  title: cn("font-medium text-pretty text-foreground phone:text-base"),
  description: cn("text-sm text-pretty text-muted-foreground"),
  actionButton: cn(buttonVariants({ variant: "secondary", size: "sm" }), "self-center"),
  cancelButton: cn(buttonVariants({ variant: "ghost", size: "sm" }), "self-center"),
  // Sonner writes data-disabled="false" on enabled buttons. The button
  // primitive's presence selector would otherwise disable taps on every X.
  closeButton: cn(
    buttonVariants({ variant: "ghost", size: "icon-sm" }),
    "absolute top-2 end-2 data-[disabled=false]:pointer-events-auto data-[disabled=false]:opacity-100 phone:top-0 phone:end-0 phone:size-11",
  ),
};

/**
 * A ref callback for a bottom dock, like the thread's approval card and composer:
 * desktop toasts sit above it while it is on screen.
 */
function toastClearance(node: HTMLElement | null): (() => void) | undefined {
  if (!node) return undefined;
  const root = document.documentElement;
  const update = () => root.style.setProperty("--toast-dock", `${node.offsetHeight}px`);
  update();
  const observer = new ResizeObserver(update);
  observer.observe(node);
  return () => {
    observer.disconnect();
    root.style.removeProperty("--toast-dock");
  };
}

/**
 * Escape on a toast folds the stack (Sonner's), and only that: marked as
 * handled, or the app's own Escape would leave Settings with it.
 */
function useEscapeStaysInToasts(): void {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && toasterOf(document.activeElement)) event.preventDefault();
    };
    // On the document: Sonner listens here too, the app's shortcuts on the window.
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, []);
}

function toasterOf(node: EventTarget | null): HTMLElement | null {
  return node instanceof Element ? node.closest<HTMLElement>("[data-sonner-toaster]") : null;
}

/**
 * Sonner sends focus back to wherever it came from as soon as it leaves the
 * stack, so Tab past the last toast loops back into it. When the stack was
 * reached by Tab, leaving it by Tab continues in document order instead. Entry
 * by the hotkey (which focuses the list itself) keeps Sonner's return.
 */
function useTabThroughToasts(): void {
  useEffect(() => {
    let entry: { from: HTMLElement | null; byHotkey: boolean } | null = null;

    const onFocusIn = (event: FocusEvent) => {
      const list = toasterOf(event.target);
      if (!list) {
        entry = null;
        return;
      }
      if (toasterOf(event.relatedTarget) === list) return;
      entry = {
        from: event.relatedTarget instanceof HTMLElement ? event.relatedTarget : null,
        byHotkey: event.target === list,
      };
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Tab" || event.defaultPrevented || event.altKey || event.ctrlKey) return;
      if (event.metaKey || !entry || entry.byHotkey) return;
      const active = document.activeElement;
      const list = toasterOf(active);
      if (!list || !(active instanceof HTMLElement)) return;
      const inside = tabbables(list);
      const edge = event.shiftKey ? inside[0] : inside[inside.length - 1];
      if (inside.length > 0 && active !== edge) return;

      const outside = tabbables(document.body).filter((el) => !list.contains(el));
      if (outside.length === 0) return;
      const after = outside.findIndex(
        (el) => list.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING,
      );
      const next = after === -1 ? 0 : after;
      const target = event.shiftKey
        ? outside[(next - 1 + outside.length) % outside.length]
        : outside[next];
      if (!target) return;

      event.preventDefault();
      const { from } = entry;
      entry = null;
      // Sonner's blur handler calls from.focus(); skip that one call.
      if (from && from !== target) {
        Object.defineProperty(from, "focus", { configurable: true, value: () => undefined });
      }
      try {
        HTMLElement.prototype.focus.call(target);
      } finally {
        if (from && from !== target) delete (from as { focus?: unknown }).focus;
      }
    };

    document.addEventListener("focusin", onFocusIn);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, []);
}

/**
 * The app's one toast stack, on Sonner. Bottom right on desktop, above the
 * composer when there is one; top centre on the phone, below the safe area.
 */
function Toaster(props: ToasterProps) {
  const { t } = useTranslation("shell");
  const theme = useDocumentTheme();
  const phone = useIsPhone();
  useTabThroughToasts();
  useEscapeStaysInToasts();
  return (
    <Sonner
      theme={theme}
      position={phone ? "top-center" : "bottom-right"}
      offset={{
        bottom: "calc(var(--toast-dock, 1.5rem) + 0.75rem + var(--rein-keyboard, 0px))",
        right: "1rem",
      }}
      mobileOffset={{
        top: "calc(env(safe-area-inset-top) + 3.25rem)",
        left: "1rem",
        right: "1rem",
      }}
      visibleToasts={2}
      duration={TOAST_DURATION}
      gap={6}
      closeButton
      icons={ICONS}
      customAriaLabel={t("toasts.region")}
      toastOptions={{
        unstyled: true,
        closeButtonAriaLabel: t("toasts.dismiss"),
        classNames: CLASS_NAMES,
      }}
      {...props}
    />
  );
}

export { Toaster, toastClearance };
