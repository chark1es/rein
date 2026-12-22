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
          <AlertDialogClose className={buttonVariants({ variant: "ghost" })}>
            {t("cancel")}
          </AlertDialogClose>
          <AlertDialogClose value="confirm" className={buttonVariants({ variant: tone })}>
            {confirmLabel}
          </AlertDialogClose>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
