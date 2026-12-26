import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { deviceAlertsPlatform } from "@/lib/platform/push";
import { shareRoute, shareText } from "@/lib/platform/share";
import { pushToast } from "@/lib/toast";

import {
  type CardOptions,
  type CardWords,
  canCopyCard,
  canShareCard,
  cardText,
  copyCard,
  drawCard,
  saveCard,
  shareCard,
} from "./recapCard";
import type { YearReview } from "./recapData";

export type Card = { status: "drawing" | "failed" } | { status: "ready"; blob: Blob; url: string };

/** The picture for `words`, drawn again when they change; nothing while they are null. */
export function useCard(review: YearReview, words: CardWords | null): Card {
  const [card, setCard] = useState<Card>({ status: "drawing" });
  useEffect(() => {
    setCard({ status: "drawing" });
    if (!words) return;
    let current = true;
    let url: string | null = null;
    drawCard(review, words).then(
      (blob) => {
        if (!current) return;
        if (!blob) {
          setCard({ status: "failed" });
          return;
        }
        url = URL.createObjectURL(blob);
        setCard({ status: "ready", blob, url });
      },
      () => {
        if (current) setCard({ status: "failed" });
      },
    );
    return () => {
      current = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [review, words]);
  return card;
}

/** Exactly the picture that is saved or shared, so nothing in it is a surprise. */
export function CardPreview({ card, words }: { card: Card; words: CardWords | null }) {
  const { t } = useTranslation("usage");
  return (
    <div className="q-recap-figure q-recap-card">
      {card.status === "ready" ? (
        <img src={card.url} alt={words ? cardText(words) : ""} width={1200} height={1500} />
      ) : card.status === "failed" ? (
        <p className="q-faint">{t("recap.share.failed")}</p>
      ) : (
        <Skeleton shape="block" />
      )}
    </div>
  );
}

function Option({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  const id = useId();
  return (
    <div className="q-recap-option">
      <span id={id}>{label}</span>
      <Switch aria-labelledby={id} checked={checked} onCheckedChange={onChange} />
    </div>
  );
}

export function ShareWords({
  review,
  words,
  card,
  options,
  onOptions,
}: {
  review: YearReview;
  /** Null while a computer is still being read: half a year is not offered. */
  words: CardWords | null;
  card: Card;
  options: CardOptions;
  onOptions: (options: CardOptions) => void;
}) {
  const { t } = useTranslation(["usage", "common"]);
  const { year } = review;
  const blob = card.status === "ready" ? card.blob : null;
  const route = shareRoute();
  const platform = deviceAlertsPlatform();
  const sharesImage = route === "web" && blob !== null && canShareCard(blob, year);

  const failed = (title: string) => pushToast({ title, variant: "error" });
  const copied = () => pushToast({ title: t("common:copied"), variant: "success" });

  async function sendText(text: string) {
    if (route === null) {
      try {
        await navigator.clipboard.writeText(text);
        copied();
      } catch {
        failed(t("recap.share.copyFailed"));
      }
      return;
    }
    if ((await shareText(text)) === "failed") failed(t("recap.share.shareFailed"));
  }

  return (
    <>
      <h3>{t("recap.share.title", { year: String(year) })}</h3>
      <p>{t("recap.share.body")}</p>
      <div className="q-recap-options">
        {review.models.length > 0 ? (
          <Option
            label={t("recap.share.model")}
            checked={options.model}
            onChange={(model) => onOptions({ ...options, model })}
          />
        ) : null}
        {review.costMicros > 0 ? (
          <Option
            label={t("recap.share.cost")}
            checked={options.cost}
            onChange={(cost) => onOptions({ ...options, cost })}
          />
        ) : null}
      </div>
      <div className="q-recap-actions">
        {sharesImage ? (
          <button
            type="button"
            className="q-btn primary"
            onClick={() => {
              void shareCard(blob, year).then((result) => {
                if (result === "failed") failed(t("recap.share.shareFailed"));
              });
            }}
          >
            {t("recap.share.shareImage")}
          </button>
        ) : null}
        {/* Android's webview has no downloads, so the button would do nothing there. */}
        {platform === "android" ? null : (
          <button
            type="button"
            className={sharesImage ? "q-btn secondary" : "q-btn primary"}
            disabled={blob === null}
            onClick={() => {
              if (blob) saveCard(blob, year);
            }}
          >
            {t("recap.share.save")}
          </button>
        )}
        {platform === null && canCopyCard() ? (
          <button
            type="button"
            className="q-btn secondary"
            disabled={blob === null}
            onClick={() => {
              if (blob) copyCard(blob).then(copied, () => failed(t("recap.share.copyFailed")));
            }}
          >
            {t("recap.share.copyImage")}
          </button>
        ) : null}
        <button
          type="button"
          className="q-btn secondary"
          disabled={words === null}
          onClick={() => {
            if (words) void sendText(cardText(words));
          }}
        >
          {route === null ? t("recap.share.copyText") : t("recap.share.shareText")}
        </button>
      </div>
    </>
  );
}
