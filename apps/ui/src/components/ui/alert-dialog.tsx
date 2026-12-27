import {
  AlertDialogBackdrop as AlertDialogBackdropPrimitive,
  AlertDialogClose as AlertDialogClosePrimitive,
  AlertDialogContent as AlertDialogContentPrimitive,
  AlertDialogDescription as AlertDialogDescriptionPrimitive,
  AlertDialog as AlertDialogPrimitive,
  AlertDialogTitle as AlertDialogTitlePrimitive,
  AlertDialogTrigger as AlertDialogTriggerPrimitive,
} from "@ui-sdk/react/alert-dialog";
import type * as React from "react";

import { backdropClassName, modalSurfaceClassName } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";

const AlertDialog = AlertDialogPrimitive;
const AlertDialogTrigger = AlertDialogTriggerPrimitive;
const AlertDialogClose = AlertDialogClosePrimitive;

/** A question that needs an answer. Stays centred on the phone, with full-width answers. */
function AlertDialogContent({
  className,
  children,
  ...props
}: Omit<React.ComponentProps<typeof AlertDialogContentPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <>
      <AlertDialogBackdropPrimitive className={backdropClassName} />
      <AlertDialogContentPrimitive
        className={cn(
          modalSurfaceClassName,
          "fixed inset-0 bottom-[var(--rein-keyboard,0px)] m-auto h-fit max-h-[calc(100dvh-var(--dialog-gap,4rem)-var(--rein-keyboard,0px))] w-[calc(100%-2rem)] max-w-100 rounded-2xl",
          "transition-[opacity,translate] duration-modal ease-enter",
          "data-starting-style:translate-y-2 data-starting-style:opacity-0",
          "data-ending-style:translate-y-1 data-ending-style:opacity-0 data-ending-style:duration-modal-exit data-ending-style:ease-exit",
          "motion-reduce:transition-opacity",
          className,
        )}
        {...props}
      >
        {children as React.ReactNode}
      </AlertDialogContentPrimitive>
    </>
  );
}

function AlertDialogHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="alert-dialog-header"
      className={cn(
        "flex min-h-0 flex-col gap-1.5 overflow-y-auto overscroll-contain px-5 py-5 phone:px-4",
        className,
      )}
      {...props}
    />
  );
}

function AlertDialogFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="alert-dialog-footer"
      className={cn(
        "flex shrink-0 flex-wrap items-center justify-end gap-2 border-t border-border px-5 py-3 [&>button]:min-h-8",
        "phone:gap-3 phone:px-4 phone:[&>button]:h-11 phone:[&>button]:flex-1",
        className,
      )}
      {...props}
    />
  );
}

function AlertDialogTitle({
  className,
  ...props
}: Omit<React.ComponentProps<typeof AlertDialogTitlePrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <AlertDialogTitlePrimitive
      className={cn(
        "m-0 text-dialog font-semibold text-balance text-foreground wrap-anywhere",
        className,
      )}
      {...props}
    />
  );
}

function AlertDialogDescription({
  className,
  ...props
}: Omit<React.ComponentProps<typeof AlertDialogDescriptionPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <AlertDialogDescriptionPrimitive
      className={cn(
        "m-0 text-sm leading-5 text-pretty text-muted-foreground wrap-anywhere phone:text-base",
        className,
      )}
      {...props}
    />
  );
}

export {
  AlertDialog,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
};
