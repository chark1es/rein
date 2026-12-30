import { useEffect, useLayoutEffect, useRef } from "react";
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
import { usePress } from "@/hooks/use-press";

/**
 * A small confirmation shared by Changes, Forges and the thread menus. It is
 * destructive by default; `tone="default"` is for a reversible step (Unpin).
 *
 * What it asks can change while it is open (another computer to restart, more
 * turns running). The focus then goes back to Cancel, and a press that began on
 * the first question never answers the second (`usePress`). `about` is what the
 * words do not say, such as the commit.
 */
export function ConfirmDialog({
  open,
  title,
  description,
  confirmLabel,
  tone = "destructive",
  about = "",
  onOpenChange,
  onConfirm,
}: {
  open: boolean;
  title: string;
  description: string;
  confirmLabel: string;
  tone?: "destructive" | "default";
  about?: string;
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
  const press = usePress();
  const pressed = JSON.stringify([question, about]);
  const { forget } = press;
  // What was still down on this question says nothing about the next one.
  useEffect(() => {
    if (!open) forget();
  }, [open, forget]);
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next, details) => {
        onOpenChange(next);
        if (
          !next &&
          details.returnValue === "confirm" &&
          press.kept(pressed, confirm.current, details.event)
        )
          onConfirm();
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
            {...press.begins(pressed)}
            className={buttonVariants({ variant: tone })}
          >
            {confirmLabel}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
