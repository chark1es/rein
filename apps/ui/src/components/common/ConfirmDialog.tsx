import { useLayoutEffect, useRef } from "react";
import { useTranslation } from "react-i18next";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { buttonVariants } from "@/components/ui/button";

/**
 * A small confirmation shared by Changes, Forges and the thread menus. It is
 * destructive by default; `tone="default"` is for a reversible step (Unpin).
 *
 * What it asks can change while it is open (another computer to restart, more
 * turns running). The focus then goes back to Cancel: a press meant for the
 * first question never answers the second.
 */
export function ConfirmDialog({
  open,
  title,
  description,
  confirmLabel,
  tone = "destructive",
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  title: string;
  description: string;
  confirmLabel: string;
  tone?: "destructive" | "default";
  onOpenChange: (open: boolean) => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation("common");
  const cancel = useRef<HTMLButtonElement | null>(null);
  const confirm = useRef<HTMLButtonElement | null>(null);
  const question = [title, description, confirmLabel].join("\u0000");
  const asked = useRef(question);
  // Before the paint: no key comes between the new words and the move.
  useLayoutEffect(() => {
    const changed = asked.current !== question;
    asked.current = question;
    if (open && changed && document.activeElement === confirm.current) cancel.current?.focus();
  }, [open, question]);
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next, details) => {
        onOpenChange(next);
        if (!next && details.returnValue === "confirm") onConfirm();
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose ref={cancel} className={buttonVariants({ variant: "ghost" })}>
            {t("cancel")}
          </AlertDialogClose>
          <AlertDialogClose
            ref={confirm}
            value="confirm"
            className={buttonVariants({ variant: tone })}
          >
            {confirmLabel}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
