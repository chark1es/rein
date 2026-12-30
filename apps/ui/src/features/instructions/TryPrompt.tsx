import "./tryPrompt.css";

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { reasonLabel } from "@/features/memory/labels";
import { previewPrompt } from "@/features/memory/textStore";
import type { MemoryPreview, MemoryPreviewItem, ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";

type Tier = "core" | "index" | "relevant" | "left_out";
const TIERS: Tier[] = ["core", "index", "relevant", "left_out"];

/**
 * Try a prompt (ADR-240, text form; DESIGN §6.7): what memory would add to
 * the first message of a new session in the picked project, and why. The
 * daemon runs the same retrieval, gate and budgets a turn does and records
 * nothing. Shown under the Effective prompt; it asks only when told to.
 */
export function TryPrompt({
  client,
  workspacePath,
  computer,
}: {
  client: ReinClient;
  /** The picked project's folder; none picked, nothing to try in. */
  workspacePath: string | null;
  computer: string;
}) {
  const { t } = useTranslation(["instructions", "memory"]);
  const { t: tm } = useTranslation("memory");
  const [prompt, setPrompt] = useState("");
  const [preview, setPreview] = useState<MemoryPreview | null>(null);
  const [error, setError] = useState<ProtoError | null>(null);
  const [busy, setBusy] = useState(false);
  const [showText, setShowText] = useState(false);

  // Another project or computer: the last answer was about something else.
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new client or folder clears the answer
  useEffect(() => {
    setPreview(null);
    setError(null);
    setShowText(false);
  }, [client, workspacePath]);

  const run = async () => {
    if (!workspacePath || busy || prompt.trim().length === 0) return;
    setBusy(true);
    setError(null);
    try {
      setPreview(await previewPrompt({ workspacePath, prompt }, client));
    } catch (caught) {
      setPreview(null);
      setError(toProtoError(caught));
    } finally {
      setBusy(false);
    }
  };

  const items = (tier: Tier): MemoryPreviewItem[] =>
    !preview ? [] : tier === "left_out" ? preview.left_out : preview[tier];
  const sent = preview ? preview.core.length + preview.index.length + preview.relevant.length : 0;

  return (
    <section className="q-group q-try" aria-labelledby="try-prompt-title">
      <h2 id="try-prompt-title">{t("tryPrompt.title")}</h2>
      <p className="desc">{t("tryPrompt.hint")}</p>
      {!workspacePath ? (
        <p className="q-ins-note">{t("tryPrompt.pickProject")}</p>
      ) : (
        <form
          className="q-try-form"
          onSubmit={(event) => {
            event.preventDefault();
            void run();
          }}
        >
          <Input
            value={prompt}
            aria-label={t("tryPrompt.label")}
            placeholder={t("tryPrompt.placeholder")}
            autoComplete="off"
            onChange={(event) => setPrompt(event.target.value)}
          />
          <Button
            type="submit"
            variant="secondary"
            disabled={busy || prompt.trim().length === 0}
            aria-busy={busy || undefined}
          >
            {t("tryPrompt.run")}
          </Button>
        </form>
      )}
      {error ? (
        <p className="q-ins-note err" role="alert">
          {error.code === "unsupported"
            ? t("tryPrompt.skipped.memory_off", { computer })
            : errorWords(error).message}
        </p>
      ) : null}
      {preview ? (
        <div className="q-try-out" role="status">
          {preview.skipped ? (
            <p className="q-ins-note">
              {t(`tryPrompt.skipped.${preview.skipped}`, {
                computer,
                project: preview.project ?? "",
              })}
            </p>
          ) : sent === 0 ? (
            <p className="q-ins-note">{t("tryPrompt.nothing")}</p>
          ) : (
            <p className="q-ins-note">
              {t("tryPrompt.summary", { count: sent, tokens: formatNumber(preview.tokens) })}
            </p>
          )}
          {preview.slash_command ? <p className="q-ins-note">{t("tryPrompt.slash")}</p> : null}
          {TIERS.filter((tier) => items(tier).length > 0).map((tier) => (
            <div key={tier} className="q-try-tier">
              <h3>{t(`tryPrompt.tier.${tier}`)}</h3>
              <ul aria-label={t(`tryPrompt.tier.${tier}`)}>
                {items(tier).map((item) => (
                  <li key={item.id}>
                    <span className="hd">
                      <span className="q-mono h">{item.handle}</span>
                      <span className="ttl">{item.title}</span>
                      {item.tokens > 0 ? (
                        <span className="tok q-num">
                          {t("tryPrompt.tokens", { count: item.tokens })}
                        </span>
                      ) : null}
                    </span>
                    <span className="why">
                      {[
                        ...item.reasons
                          .filter(
                            (reason) => !reason.startsWith("scope: ") && reason !== "title index",
                          )
                          .map((reason) =>
                            reason === "budget"
                              ? t("tryPrompt.budget")
                              : reason === "in core"
                                ? t("tryPrompt.inCore")
                                : reasonLabel(tm, reason),
                          ),
                        item.scope === "global" ? tm("scope.global") : null,
                        item.score !== null && item.score !== undefined
                          ? t("tryPrompt.score", {
                              score: formatNumber(item.score, { maximumFractionDigits: 3 }),
                            })
                          : null,
                      ]
                        .filter((part): part is string => Boolean(part))
                        .join(" · ")}
                    </span>
                  </li>
                ))}
              </ul>
            </div>
          ))}
          {preview.text ? (
            <>
              <button
                type="button"
                className="q-link text-xs"
                aria-expanded={showText}
                onClick={() => setShowText(!showText)}
              >
                <SwapLabel
                  labels={[t("tryPrompt.showText"), t("tryPrompt.hideText")]}
                  on={showText}
                />
              </button>
              {showText ? <pre className="q-ins-text">{preview.text}</pre> : null}
            </>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
