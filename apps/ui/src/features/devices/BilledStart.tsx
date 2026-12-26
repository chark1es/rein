/**
 * The question before a cloud device starts (ADR-153): it is billed to the
 * person's own account from here until it ends. The answer carries the time
 * limit shown, so the computer refuses one that was raised meanwhile.
 */

import { useRef } from "react";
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
import type { DeviceLease } from "@/gen";

/** What is being asked about: the device and the limits it had then. */
export type BilledQuestion = { id: string; name: string; lease: DeviceLease };

export function BilledStart({
  question,
  onAnswer,
}: {
  /** `null` while nothing is asked. */
  question: BilledQuestion | null;
  /** The question, when the person agreed; `null` when they did not. */
  onAnswer: (agreed: BilledQuestion | null) => void;
}) {
  const { t } = useTranslation(["devices", "common"]);
  // The words stay while the dialog leaves.
  const last = useRef(question);
  if (question) last.current = question;
  const shown = last.current;
  const idle = shown?.lease.idle_minutes;
  return (
    <AlertDialog
      open={question !== null}
      onOpenChange={(open, details) => {
        if (!open) onAnswer(details.returnValue === "confirm" ? question : null);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("billed.title", { name: shown?.name ?? "" })}</AlertDialogTitle>
          <AlertDialogDescription>
            {t("billed.body", { count: shown?.lease.max_minutes ?? 0 })}
            {idle === undefined ? null : ` ${t("billed.idle", { count: idle })}`}{" "}
            {t("billed.price")}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogClose className={buttonVariants({ variant: "ghost" })}>
            {t("common:cancel")}
          </AlertDialogClose>
          <AlertDialogClose value="confirm" className={buttonVariants({ variant: "default" })}>
            {t("billed.confirm")}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
