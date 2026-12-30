import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { ThreadId } from "@/gen";
import { dropEmptyFields, useFormDraft } from "@/hooks/use-form-draft";
import { isImeKey } from "@/lib/softwareKeyboard";
import { renameThread } from "@/lib/store/appStore";

/**
 * Renames one thread. A name typed here is final: title generation never
 * replaces it, even when a model answer arrives afterwards.
 */
export function RenameThreadDialog({
  threadId,
  initial,
  open,
  onOpenChange,
}: {
  threadId: ThreadId;
  initial: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation(["dialogs", "common"]);
  // A typed name outlives the dialog being taken off screen (another thread,
  // a reload); closing it gives the name up.
  const written = useFormDraft(["rename", threadId]);
  const [seed, setSeed] = useState(initial);
  const value = written.typed.title ?? seed;
  const [saving, setSaving] = useState(false);
  // The name the dialog opened with, and the thread it was opened for.
  const seeded = useRef(initial);
  const openedFor = useRef<ThreadId | null>(null);
  const input = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) {
      openedFor.current = null;
      return;
    }
    // Seed once per open, or when the dialog switches threads. A generated
    // title arriving while the dialog is open is not the person's draft and
    // must never replace what they are typing.
    if (openedFor.current === threadId) return;
    openedFor.current = threadId;
    seeded.current = initial;
    setSeed(initial);
    dropEmptyFields(["rename", threadId], ["title"]);
    setSaving(false);
    const frame = window.requestAnimationFrame(() => input.current?.select());
    return () => window.cancelAnimationFrame(frame);
  }, [open, threadId, initial]);

  const close = () => {
    written.clear();
    onOpenChange(false);
  };

  const submit = async () => {
    const title = value.trim();
    if (!title) return;
    // An untouched draft still records a rename when the live title changed
    // underneath: the person is confirming the name the dialog opened with,
    // and a generated title must not quietly win.
    if (title === seeded.current && initial === seeded.current) {
      close();
      return;
    }
    const sent = written.read();
    setSaving(true);
    const ok = await renameThread(threadId, title);
    setSaving(false);
    if (!ok) return;
    written.clear(sent);
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? onOpenChange(true) : close())}>
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>{t("rename.title")}</DialogTitle>
          <DialogDescription>{t("rename.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <input
            ref={input}
            className="q-input"
            dir="auto"
            aria-label={t("rename.field")}
            value={value}
            maxLength={200}
            onChange={(event) => written.type({ title: event.target.value })}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !isImeKey(event)) {
                event.preventDefault();
                void submit();
              }
            }}
          />
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={close}>
            {t("common:cancel")}
          </Button>
          <Button disabled={saving || !value.trim()} onClick={() => void submit()}>
            <SwapLabel labels={[t("rename.save"), t("common:saving")]} on={saving} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
