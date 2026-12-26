import { SquareIcon, Volume2Icon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";

import { readAloudSupported, startReadAloud, stopReadAloud, useReadingAloud } from "./readAloud";

/**
 * Reads one reply aloud, or stops it (ADR-282). Quiet like Copy beside it,
 * but it stays visible while it reads. Absent where the device has no
 * speech synthesis.
 */
export function ReadAloudButton({
  threadId,
  itemId,
  text,
}: {
  threadId: string;
  itemId: string;
  text: string;
}) {
  const { t } = useTranslation("thread");
  const id = `${threadId}/${itemId}`;
  const reading = useReadingAloud(id);
  if (!readAloudSupported() || !text.trim()) return null;
  const label = reading ? t("message.readAloudStop") : t("message.readAloud");
  return (
    <Tip label={label}>
      <button
        type="button"
        className="q-msg-act"
        aria-label={label}
        data-reading={reading ? "" : undefined}
        onClick={() => (reading ? stopReadAloud(id) : startReadAloud(id, text, threadId))}
      >
        {reading ? (
          <SquareIcon className="q-icon s14" strokeWidth={2} fill="currentColor" aria-hidden />
        ) : (
          <Volume2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        )}
      </button>
    </Tip>
  );
}
