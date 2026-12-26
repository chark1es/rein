import { useEffect } from "react";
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
import type { QuitAnswer } from "@/lib/platform/desktopShell";

/**
 * Asks before quitting stops agents on this computer (ADR-261). Keep running
 * comes first, so it has the focus and `↵` never stops anything; it puts the
 * window where closing it does. Escape changes nothing.
 */
export function QuitDialog({
  turns,
  answer,
}: {
  turns: number;
  answer: (answer: QuitAnswer) => void;
}) {
  const { t } = useTranslation("shell");
  // The shell quits when nothing says the question is on screen.
  useEffect(() => answer("shown"), [answer]);
  return (
    <AlertDialog
      open
      onOpenChange={(open, details) => {
        if (open) return;
        const choice = details.returnValue;
        answer(choice === "keep" || choice === "quit" ? choice : "cancel");
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("quitQuestion.title")}</AlertDialogTitle>
          <AlertDialogDescription>
            {t("quitQuestion.body", { count: turns })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose value="keep" className={buttonVariants({ variant: "ghost" })}>
            {t("quitQuestion.keep")}
          </AlertDialogClose>
          <AlertDialogClose value="quit" className={buttonVariants({ variant: "destructive" })}>
            {t("quitQuestion.quit")}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
