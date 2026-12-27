import {
  DrawerBackdrop as DrawerBackdropPrimitive,
  DrawerClose as DrawerClosePrimitive,
  DrawerContent as DrawerContentPrimitive,
  DrawerDescription as DrawerDescriptionPrimitive,
  Drawer as DrawerPrimitive,
  DrawerTitle as DrawerTitlePrimitive,
  DrawerTrigger as DrawerTriggerPrimitive,
} from "@ui-sdk/react/drawer";
import type * as React from "react";

import { modalSurfaceClassName, SheetGrabber } from "@/components/ui/dialog";
import { useOpenAfterMount } from "@/hooks/use-open-after-mount";
import { sheetSurfaceRef } from "@/lib/sheet-motion";
import { cn } from "@/lib/utils";

/**
 * A bottom sheet for phone-only surfaces. Dialogs become sheets on their own.
 * One that mounts open (`<Sheet defaultOpen>`) still rises in.
 */
function Sheet({
  open,
  defaultOpen,
  onOpenChange,
  ...props
}: React.ComponentProps<typeof DrawerPrimitive>) {
  const openProps = useOpenAfterMount({ open, defaultOpen, onOpenChange });
  return <DrawerPrimitive {...props} {...openProps} />;
}
const SheetTrigger = DrawerTriggerPrimitive;
const SheetClose = DrawerClosePrimitive;

type SheetContentProps = Omit<React.ComponentProps<typeof DrawerContentPrimitive>, "className"> & {
  className?: string;
  size?: "auto" | "large";
};

function SheetContent({ className, size = "auto", children, ...props }: SheetContentProps) {
  return (
    <>
      <DrawerBackdropPrimitive className="fixed inset-0 bg-scrim" />
      <DrawerContentPrimitive
        ref={sheetSurfaceRef}
        data-size={size}
        className={cn(
          modalSurfaceClassName,
          "w-full rounded-t-2xl pb-safe",
          // UI SDK lifts the sheet by `--keyboard-inset`; its top must stay on screen.
          size === "large"
            ? "h-[calc(100dvh-env(safe-area-inset-top)-0.5rem-var(--keyboard-inset,0px))]"
            : "max-h-[calc(92dvh-var(--keyboard-inset,0px))]",
          className,
        )}
        {...props}
      >
        <SheetGrabber />
        {children as React.ReactNode}
      </DrawerContentPrimitive>
    </>
  );
}

function SheetHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-header"
      className={cn("flex shrink-0 items-start gap-3 px-4 pt-3 pb-3", className)}
      {...props}
    />
  );
}

/** The sheet's scrolling part. `flex-auto`, not `flex-1`, as DialogBody explains (WebKit). */
function SheetBody({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-body"
      className={cn(
        "flex min-h-0 flex-auto flex-col gap-3 overflow-y-auto overscroll-contain px-4 pb-4",
        className,
      )}
      {...props}
    />
  );
}

function SheetFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-footer"
      className={cn(
        // Equal columns: flex-1 would still give a bordered button its border.
        "grid shrink-0 grid-flow-col auto-cols-fr items-center gap-3 border-t border-border px-4 pt-3 [&>button]:h-11 [&>button]:justify-center",
        className,
      )}
      {...props}
    />
  );
}

function SheetTitle({
  className,
  ...props
}: Omit<React.ComponentProps<typeof DrawerTitlePrimitive>, "className"> & { className?: string }) {
  return (
    <DrawerTitlePrimitive
      className={cn(
        "m-0 text-dialog font-semibold text-balance text-foreground wrap-anywhere",
        className,
      )}
      {...props}
    />
  );
}

function SheetDescription({
  className,
  ...props
}: Omit<React.ComponentProps<typeof DrawerDescriptionPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <DrawerDescriptionPrimitive
      className={cn(
        "m-0 text-sm leading-5 text-pretty text-muted-foreground wrap-anywhere phone:text-base",
        className,
      )}
      {...props}
    />
  );
}

export {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  type SheetContentProps,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
};
