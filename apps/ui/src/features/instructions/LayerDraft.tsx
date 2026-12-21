import "@/features/sync/sync.css";

import { type ReactNode, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { applyDraft, discardDraft, readDraft } from "@/features/sync/store";
import type { InstructionLayer, InstructionLayerRef, InstructionRefusal, VaultDraft } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { pushToast } from "@/lib/toast";

/**
 * A layer edited on two computers at once (ADR-249): the other computer's
 * text is in use and this computer's is kept. Both side by side, a line only
 * one has tinted, with "Use mine" (saves it, and it syncs as the next
 * revision) and "Keep theirs". Prose is never merged.
 */
export function LayerDraft({
  client,
  layer,
  current,
  onChanged,
  refusalText,
}: {
  client: ReinClient;
  layer: InstructionLayerRef;
  /** The layer in use, as the editor last read it. */
  current: InstructionLayer | null;
  /** The layer as stored after "Use mine". */
  onChanged: (next: InstructionLayer) => void;
  /** Why a save was refused, in the editor's words. */
  refusalText: (refusal: InstructionRefusal) => ReactNode;
}) {
  const { t } = useTranslation("instructions");
  const [draft, setDraft] = useState<VaultDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<ReactNode>(null);
  const layerKey = JSON.stringify(layer);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `layerKey` names the layer
  useEffect(() => {
    let live = true;
    setDraft(null);
    readDraft(client, layer)
      .then((next) => live && setDraft(next))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [client, layerKey]);

  if (!draft || !current) return null;

  const takeMine = async () => {
    setBusy(true);
    setProblem(null);
    try {
      const outcome = await applyDraft(client, layer);
      if (outcome.outcome === "saved") {
        setDraft(null);
        onChanged(outcome.layer);
        pushToast({ title: t("draft.used"), variant: "success" });
      } else if (outcome.outcome === "stale") {
        setProblem(t("draft.stale"));
      } else {
        setProblem(refusalText(outcome.refusal));
      }
    } catch (error) {
      pushToast({
        title: t("draft.failed"),
        description: errorWords(toProtoError(error)).message,
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  const keepTheirs = async () => {
    setBusy(true);
    try {
      await discardDraft(client, layer);
      setDraft(null);
    } catch (error) {
      pushToast({
        title: t("draft.failed"),
        description: errorWords(toProtoError(error)).message,
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  const theirs = current.body.split("\n");
  const mine = draft.body.split("\n");
  const theirSet = new Set(theirs);
  const mineSet = new Set(mine);

  return (
    <div className="q-ins-callout" role="status">
      <span className="ttl">{t("draft.title")}</span>
      <span>{t("draft.body", { computer: draft.from_computer })}</span>
      <div className="q-sync-compare">
        <section className="col" aria-label={t("draft.inUse")}>
          <div className="hd">{t("draft.inUse")}</div>
          <pre>
            {theirs.map((line, index) => (
              <span
                // biome-ignore lint/suspicious/noArrayIndexKey: lines repeat; their order is the identity
                key={index}
                className={mineSet.has(line) ? "ln" : "ln del"}
              >
                {line || " "}
              </span>
            ))}
          </pre>
        </section>
        <section className="col" aria-label={t("draft.yours")}>
          <div className="hd">{t("draft.yours")}</div>
          <pre>
            {mine.map((line, index) => (
              <span
                // biome-ignore lint/suspicious/noArrayIndexKey: lines repeat; their order is the identity
                key={index}
                className={theirSet.has(line) ? "ln" : "ln add"}
              >
                {line || " "}
              </span>
            ))}
          </pre>
        </section>
      </div>
      {problem ? (
        <span className="q-danger" role="alert">
          {problem}
        </span>
      ) : null}
      <div className="acts">
        <Button size="sm" disabled={busy} onClick={() => void takeMine()}>
          {t("draft.useMine")}
        </Button>
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => void keepTheirs()}>
          {t("draft.keepTheirs")}
        </Button>
      </div>
    </div>
  );
}
