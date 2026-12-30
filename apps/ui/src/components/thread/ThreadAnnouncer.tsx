import type { TFunction } from "i18next";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { speakableText } from "@/features/voice/speakable";
import type { StreamTurn } from "@/lib/store/projection";
import { stoppedNotice } from "@/lib/turn";
import { toolLabel } from "./toolPresentation";
import { type News, TurnNews } from "./turnNews";

/** Most of a reply that is read out by itself; the whole of it is in the thread. */
const SPOKEN_CHARS = 1_000;

function words(news: News, t: TFunction<["thread", "threadShell"]>): string {
  switch (news.kind) {
    case "message": {
      const text = speakableText(news.text);
      return text.length > SPOKEN_CHARS ? `${text.slice(0, SPOKEN_CHARS)}…` : text;
    }
    case "step":
      return t("announce.step", { tool: toolLabel(news.tool) });
    case "approval":
      return t("threadShell:approval.label");
    case "ended":
      if (news.status === "failed" || news.status === "interrupted") {
        return t(`turn.${news.status}`);
      }
      return stoppedNotice(news.status) ?? t("announce.finished");
  }
}

/**
 * Reads out what the agent does in the open thread, also while the reader is
 * further back and its row is not on the page (ADR-315). The stream around the
 * rows says nothing itself. One for each thread shown: it is keyed with the
 * stream.
 */
export function ThreadAnnouncer({ turns }: { turns: readonly StreamTurn[] }) {
  const { t } = useTranslation(["thread", "threadShell"]);
  const [told] = useState(() => new TurnNews(turns));
  const [said, setSaid] = useState<{ key: number; text: string }[]>([]);
  useEffect(() => {
    // A reply can be all code, which is not read out.
    const news = told
      .next(turns, Date.now())
      .map((each) => words(each, t))
      .filter(Boolean);
    if (news.length === 0) return;
    // Only what was just said stays, or the thread would be there twice.
    setSaid((before) => {
      const first = (before.at(-1)?.key ?? 0) + 1;
      return news.map((text, index) => ({ key: first + index, text }));
    });
  }, [turns, told, t]);
  return (
    // Not selectable: Select all and Copy would give the last reply twice.
    <div
      className="sr-only select-none"
      aria-live="polite"
      aria-relevant="additions"
      data-thread-news
    >
      {said.map(({ key, text }) => (
        <p key={key}>{text}</p>
      ))}
    </div>
  );
}
