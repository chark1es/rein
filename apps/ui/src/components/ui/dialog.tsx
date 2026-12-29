import {
  DialogBackdrop as DialogBackdropPrimitive,
  DialogClose as DialogClosePrimitive,
  DialogContent as DialogContentPrimitive,
  DialogDescription as DialogDescriptionPrimitive,
  Dialog as DialogPrimitive,
  type DialogProps as DialogPrimitiveProps,
  DialogTitle as DialogTitlePrimitive,
  DialogTrigger as DialogTriggerPrimitive,
} from "@ui-sdk/react/dialog";
import { cva, type VariantProps } from "class-variance-authority";
import { XIcon } from "lucide-react";
import * as React from "react";
import { useTranslation } from "react-i18next";

import { useIsPhone } from "@/hooks/use-media-query";
import { useOpenAfterMount } from "@/hooks/use-open-after-mount";
import { sheetSurfaceRef } from "@/lib/sheet-motion";
import { cn } from "@/lib/utils";

const DialogSheetContext = React.createContext(false);
const DialogCloseButtonContext = React.createContext(true);

/** True inside a dialog that presents as a phone bottom sheet. */
function useDialogSheet(): boolean {
  return React.useContext(DialogSheetContext);
}

type DialogProps = DialogPrimitiveProps;

/**
 * A modal task. On the phone layout it presents as a bottom sheet. One that
 * is rendered already open still animates in (`useOpenAfterMount`).
 */
function Dialog({ presentation, open, defaultOpen, onOpenChange, ...props }: DialogProps) {
  const phone = useIsPhone();
  const sheet = presentation === "sheet" || (presentation !== "dialog" && phone);
  const openProps = useOpenAfterMount({ open, defaultOpen, onOpenChange });
  return (
    <DialogSheetContext value={sheet}>
      <DialogPrimitive presentation={sheet ? "sheet" : "dialog"} {...props} {...openProps} />
    </DialogSheetContext>
  );
}

const DialogTrigger = DialogTriggerPrimitive;

const backdropClassName = cn(
  "fixed inset-0 bg-scrim",
  "transition-opacity duration-modal ease-enter data-starting-style:opacity-0",
  "data-ending-style:opacity-0 data-ending-style:duration-modal-exit data-ending-style:ease-exit",
  "motion-reduce:transition-none",
);

/** The modal surface both dialogs and alert dialogs share. */
const modalSurfaceClassName = cn(
  "flex flex-col overflow-hidden bg-popover text-sm text-popover-foreground outline-none",
  "shadow-modal",
);

/**
 * Where a dialog's top edge sits: the command palette's place, or the window's
 * edge while the keyboard is up. Held there, not centred, a dialog that fills
 * in (a list arriving, an error, a longer step) grows downwards and its title
 * never moves (ADR-299). A small question does not change, so `AlertDialog`
 * stays centred.
 */
const dialogTopClassName =
  "[--dialog-top:min(var(--dialog-gap,6rem),clamp(1rem,12dvh,6rem))] top-(--dialog-top)";

const dialogContentVariants = cva(
  [
    modalSurfaceClassName,
    dialogTopClassName,
    "fixed inset-x-0 bottom-auto mx-auto my-0 h-fit max-h-[calc(100dvh-var(--dialog-top)-1rem-var(--rein-keyboard,0px))] w-[calc(100%-2rem)] rounded-2xl",
    "transition-[opacity,translate] duration-modal ease-enter",
    "data-starting-style:translate-y-2 data-starting-style:opacity-0",
    "data-ending-style:translate-y-1 data-ending-style:opacity-0 data-ending-style:duration-modal-exit data-ending-style:ease-exit",
    "motion-reduce:transition-opacity",
  ],
  {
    variants: {
      size: {
        sm: "max-w-100",
        md: "max-w-130",
        lg: "max-w-160",
        xl: "max-w-200",
      },
    },
    defaultVariants: { size: "md" },
  },
);

const sheetContentClassName = cn(
  modalSurfaceClassName,
  // `--keyboard-inset` is UI SDK's: it lifts the sheet above the keyboard.
  "max-h-[calc(92dvh-var(--keyboard-inset,0px))] w-full rounded-t-2xl pb-safe [--sheet-backdrop:var(--scrim)]",
);

type DialogContentProps = Omit<React.ComponentProps<typeof DialogContentPrimitive>, "className"> &
  VariantProps<typeof dialogContentVariants> & {
    className?: string;
    showCloseButton?: boolean;
  };

const FIRST_FIELD = [
  "[data-autofocus]",
  '[data-slot="dialog-body"] :is(input, textarea, select, [contenteditable="true"]):not(:disabled, [type="hidden"], [tabindex="-1"])',
  // Cancel or Close, the borderless ones. Never a button that does the thing:
  // the Enter that opened the dialog may still be held.
  '[data-slot="dialog-footer"] :is([data-variant="ghost"], .q-btn.ghost):not(:disabled)',
];

function DialogContent({
  className,
  size,
  showCloseButton = true,
  initialFocus,
  children,
  ref,
  ...props
}: DialogContentProps) {
  const sheet = useDialogSheet();
  const content = React.useRef<HTMLDivElement>(null);
  const contentRef = React.useCallback(
    (node: HTMLDivElement | null) => {
      content.current = node;
      if (typeof ref === "function") ref(node);
      else if (ref) ref.current = node;
      // React 19 calls a ref's returned cleanup instead of calling it with null.
      const stop = sheetSurfaceRef(node);
      return () => {
        content.current = null;
        if (typeof ref === "function") ref(null);
        else if (ref) ref.current = null;
        stop?.();
      };
    },
    [ref],
  );
  // The close button comes first in the header, so the default "first focusable"
  // would land there; start on the task instead, as React's autoFocus intends.
  const firstField = React.useCallback(() => {
    const node = content.current;
    if (!node) return null;
    for (const selector of FIRST_FIELD) {
      const found = node.querySelector<HTMLElement>(selector);
      if (found) return found;
    }
    return node;
  }, []);
  return (
    <>
      {sheet ? null : <DialogBackdropPrimitive className={backdropClassName} />}
      <DialogContentPrimitive
        ref={contentRef}
        initialFocus={initialFocus ?? firstField}
        className={cn(sheet ? sheetContentClassName : dialogContentVariants({ size }), className)}
        data-size={size ?? "md"}
        {...props}
      >
        {sheet ? <SheetGrabber /> : null}
        <DialogCloseButtonContext value={showCloseButton}>
          {children as React.ReactNode}
        </DialogCloseButtonContext>
      </DialogContentPrimitive>
    </>
  );
}

/** The sheet's grab handle. Swiping is the sheet's own; this only shows it can move. */
function SheetGrabber() {
  return (
    <div data-slot="sheet-grabber" aria-hidden="true" className="flex shrink-0 justify-center pt-2">
      <div className="h-1 w-9 rounded-full bg-line-2" />
    </div>
  );
}

function DialogCloseIcon({ className }: { className?: string }) {
  const { t } = useTranslation("common");
  return (
    <DialogClosePrimitive
      aria-label={t("close")}
      className={cn(
        "hit-area relative -mt-1 -me-2 inline-flex size-8 shrink-0 cursor-default items-center justify-center rounded-md text-muted-foreground",
        "transition-colors duration-micro ease-enter hover:bg-accent hover:text-foreground",
        "outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
        className,
      )}
    >
      <XIcon className="size-4" aria-hidden="true" />
    </DialogClosePrimitive>
  );
}

/** Title row: the title and description on the left, the close button on the title's line. */
function DialogHeader({ className, children, ...props }: React.ComponentProps<"div">) {
  const showClose = React.useContext(DialogCloseButtonContext);
  const sheet = useDialogSheet();
  return (
    <div
      data-slot="dialog-header"
      className={cn(
        "flex shrink-0 items-start gap-3 px-5 pt-5 pb-3",
        sheet && "px-4 pt-3",
        className,
      )}
      {...props}
    >
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">{children}</div>
      {showClose ? <DialogCloseIcon /> : null}
    </div>
  );
}

/**
 * The part between header and footer; it scrolls when the dialog is taller than the window.
 * `flex-auto`, not `flex-1`: the surface is `height: fit-content` (ui-sdk sets it on dialogs
 * and bottom drawers), and WebKit (macOS, iOS) sized it from a 0% basis on this scrolling
 * body, collapsing every dialog to its header there. Never pass `flex-1` to a body.
 */
function DialogBody({ className, ...props }: React.ComponentProps<"div">) {
  const sheet = useDialogSheet();
  return (
    <div
      data-slot="dialog-body"
      className={cn(
        "flex min-h-0 flex-auto flex-col gap-4 overflow-y-auto overscroll-contain px-5 pt-1 pb-5",
        // The bar's room is kept, and taken from the padding, so fields end on
        // the header's and footer's edge with or without a bar.
        "[scrollbar-gutter:stable] pe-[max(0px,calc(1.25rem-var(--bar-room)))]",
        sheet && "px-4 pe-[max(0px,calc(1rem-var(--bar-room)))] pb-4",
        className,
      )}
      {...props}
    />
  );
}

/** Actions, secondary before primary so the primary sits rightmost. Full-width 44 px on a sheet. */
function DialogFooter({ className, ...props }: React.ComponentProps<"div">) {
  const sheet = useDialogSheet();
  return (
    <div
      data-slot="dialog-footer"
      className={cn(
        "flex shrink-0 items-center flex-wrap justify-end gap-2 border-t border-border px-5 py-3 [&>button]:min-h-8",
        sheet &&
          "gap-3 bg-popover px-4 [&>button]:h-11 [&>button]:flex-1 [&>button]:justify-center",
        className,
      )}
      {...props}
    />
  );
}

function DialogTitle({
  className,
  ...props
}: Omit<React.ComponentProps<typeof DialogTitlePrimitive>, "className"> & { className?: string }) {
  return (
    <DialogTitlePrimitive
      className={cn(
        "m-0 text-dialog font-semibold text-balance text-foreground wrap-anywhere",
        className,
      )}
      {...props}
    />
  );
}

function DialogDescription({
  className,
  ...props
}: Omit<React.ComponentProps<typeof DialogDescriptionPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <DialogDescriptionPrimitive
      className={cn(
        "m-0 text-sm leading-5 text-pretty text-muted-foreground wrap-anywhere phone:text-base",
        className,
      )}
      {...props}
    />
  );
}

const DialogClose = DialogClosePrimitive;

export {
  backdropClassName,
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  type DialogContentProps,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  type DialogProps,
  DialogTitle,
  DialogTrigger,
  modalSurfaceClassName,
  SheetGrabber,
  useDialogSheet,
};
