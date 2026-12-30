import "@/styles/memory.css";
import { BookMarkedIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import type { ToolCall } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { pushToast } from "@/lib/store/appStore";
import { undoMemorySave } from "./changes";
import { useMemoryCanWrite } from "./store";

/** rein's own `memory_remember`, in every harness's spelling. */
const REMEMBER = /(^|_)rein_+memory_remember$/i;
const MEMORY_ID = /\bmem_[0-9a-z-]+/gi;

/** What an agent's save to memory did, read from the finished tool call. */
export type MemorySave = { status: "active" | "suggested"; title: string; id: string };

/**
 * A finished `rein__memory_remember` call that saved a note, or `null` for
 * anything else (still running, a duplicate, a refusal). The daemon's answer
 * starts with "Saved to memory:" or "Sent …" and carries the note's id.
 */
export function memorySave(call: ToolCall): MemorySave | null {
  if (!REMEMBER.test(call.name) || call.status !== "completed" || !call.output) return null;
  // The answer starts with the note's title, which may itself hold `mem_…`;
  // the id rein wrote comes last.
  const id = call.output.match(MEMORY_ID)?.at(-1);
  if (!id) return null;
  const input = call.input as { title?: unknown } | null;
  const title = typeof input?.title === "string" ? input.title : "";
  if (call.output.includes("Saved to memory:")) return { status: "active", title, id };
  if (call.output.includes("to the person for review")) return { status: "suggested", title, id };
  return null;
}

/**
 * The thread's row for an agent's save (ADR-240): "Saved to memory: title"
 * with Undo, which archives the note. A suggestion says it waits for the
 * person and has nothing to undo.
 */
export function MemorySavedRow({ save }: { save: MemorySave }) {
  const { t } = useTranslation("memory");
  const canWrite = useMemoryCanWrite();
  const [state, setState] = useState<"idle" | "busy" | "undone">("idle");
  const undo = () => {
    setState("busy");
    undoMemorySave(save.id)
      .then(() => setState("undone"))
      .catch((error) => {
        setState("idle");
        pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
      });
  };
  return (
    <div className="q-tool-item">
      <div className="q-tool q-mem-saved" role="status">
        <span className="st">
          <BookMarkedIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        <span className="lbl">
          <span className="verb">
            {state === "undone"
              ? t("toolRow.undone")
              : save.status === "active"
                ? t("toolRow.saved")
                : t("toolRow.suggested")}
          </span>
          {save.title ? <span className="tgt">{save.title}</span> : null}
        </span>
        {save.status === "active" && state !== "undone" && canWrite ? (
          <button type="button" className="q-link m" disabled={state === "busy"} onClick={undo}>
            {t("toolRow.undo")}
          </button>
        ) : null}
      </div>
    </div>
  );
}
