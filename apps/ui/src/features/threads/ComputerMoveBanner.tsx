import { MonitorIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ComputerMove } from "@/gen";
import { openThread, sliceFor, threadTarget, useApp } from "@/lib/store/appStore";
import { scopedThreadId } from "@/lib/store/machines";
import { pushToast } from "@/lib/toast";
import {
  moveBlockReason,
  reachableMachines,
  showComputerMove,
  useMoveHarness,
} from "./computerMove";

/** Follow only after the destination row arrives. Losing the connection
 * between departure and that upsert must leave a usable link on the source. */
export function ComputerMoveBanner({ id, move }: { id: string; move: ComputerMove }) {
  const { t } = useTranslation("sidebar");
  const [saving, setSaving] = useState(false);
  const target = useApp((state) => {
    if (move.phase.state !== "departed") return null;
    const key = reachableMachines(state).find((entry) => entry.id === move.computer)?.key;
    return key && sliceFor(key, state)?.threads[move.phase.thread_id]
      ? scopedThreadId(key, move.phase.thread_id)
      : null;
  });
  const enabled = useApp((state) => state.threadMoves);
  // Follow a move we watched. Reopening the read-only source later must
  // leave it open, including when its computer comes back online.
  const watching = useRef<string | null>(null);
  useEffect(() => {
    if (move.phase.state !== "departed") watching.current = move.id;
    if (target && watching.current === move.id) {
      watching.current = null;
      openThread(target);
    }
  }, [target, move.id, move.phase.state]);
  async function keep() {
    setSaving(true);
    try {
      const { client, threadId } = threadTarget(id);
      if (!client) return;
      await client.request({ type: "cancel_thread_move", thread_id: threadId, move_id: move.id });
    } catch {
      pushToast({ variant: "error", title: t("computerMove.offline") });
    } finally {
      setSaving(false);
    }
  }
  const phase = move.phase;
  const name = { computer: move.name, harness: useMoveHarness(id) };
  const title =
    moveBlockReason(move) ??
    (phase.state === "pending" ? t("computerMove.pending", name) : t("computerMove.failed", name));
  const note =
    phase.state === "pending"
      ? t("computerMove.keepHint")
      : phase.state === "failed"
        ? t(`computerMove.${phase.reason}`, {
            ...name,
            defaultValue: t("computerMove.unknown", name),
          })
        : null;
  return (
    <div role="status" className="q-resume-bar q-restart-bar q-move-bar">
      <MonitorIcon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">{title}</span>
        {note ? <span className="q-restart-note">{note}</span> : null}
      </div>
      {phase.state !== "departing" ? (
        <div className="q-resume-acts">
          {phase.state === "pending" ? (
            <button
              type="button"
              className="q-resume-act primary"
              disabled={saving}
              onClick={() => void keep()}
            >
              {t("computerMove.keep")}
            </button>
          ) : null}
          {phase.state === "departed" ? (
            <button
              type="button"
              className="q-resume-act primary"
              disabled={!target}
              title={!target ? t("computerMove.needBoth") : undefined}
              onClick={() => target && openThread(target)}
            >
              {t("computerMove.open")}
            </button>
          ) : null}
          {phase.state === "failed" && enabled ? (
            <button
              type="button"
              className="q-resume-act primary"
              onClick={() => showComputerMove(id)}
            >
              {t("computerMove.retry")}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
