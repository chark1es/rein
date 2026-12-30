import { RefreshCwIcon } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { formatCost, formatTokens } from "@/lib/format";
import { formatList, formatNumber, useActiveLocale } from "@/lib/i18n";
import type { MachineKey } from "@/lib/store/machines";

import { formatSpan, groupLabel, seriesColor } from "../presentation";
import { RecapFigure } from "./RecapFigure";
import { CardPreview, ShareWords, useCard } from "./RecapShare";
import { type CardOptions, cardWords, PRIVATE_CARD } from "./recapCard";
import {
  combineYears,
  type DaySpan,
  defaultYear,
  monthSpan,
  spanLength,
  type YearReview,
} from "./recapData";
import {
  type ReadStatus,
  readStatus,
  useEarliestYear,
  useRecapComputers,
  useYearReads,
} from "./recapReads";
import { dayName, monthName, percentText } from "./recapWords";
import "./recap.css";

type Step = "year" | "busiest" | "streak" | "tools" | "computers" | "share";

const ALL = "all";
/** Rows a ranking shows; the Usage page has the rest. */
const HARNESS_ROWS = 4;
const MODEL_ROWS = 3;

/** One row of a ranking: who, how much, and its share as a bar. */
function RankRow({
  name,
  tokens,
  whole,
  color,
}: {
  name: string;
  tokens: number;
  whole: number;
  color: string;
}) {
  const { t } = useTranslation("usage");
  return (
    <li>
      <span className="name" title={name}>
        {name}
      </span>
      <span className="num q-muted">
        {t("recap.rank", { tokens: formatTokens(tokens), percent: percentText(tokens, whole) })}
      </span>
      <span className="bar" aria-hidden>
        <i style={{ width: `${whole > 0 ? (tokens / whole) * 100 : 0}%`, background: color }} />
      </span>
    </li>
  );
}

function YearWords({ review }: { review: YearReview }) {
  const { t } = useTranslation("usage");
  const year = String(review.year);
  return (
    <>
      <h3>
        {review.soFar
          ? t("recap.year.titleSoFar", { count: review.turns, year })
          : t("recap.year.title", { count: review.turns, year })}
      </h3>
      <p>{t("recap.year.body")}</p>
      <dl className="q-recap-facts">
        <div>
          <dt>{t("recap.facts.tokens")}</dt>
          <dd className="num">{formatTokens(review.tokens)}</dd>
        </div>
        <div>
          <dt>{t("recap.facts.activeDays")}</dt>
          <dd className="num">{formatNumber(review.activeDays)}</dd>
        </div>
        <div>
          <dt>{t("recap.facts.activeTime")}</dt>
          <dd className="num">{formatSpan(review.activeMs)}</dd>
        </div>
        <div>
          <dt>{t("recap.facts.cost")}</dt>
          <dd className="num">{formatCost(review.costMicros)}</dd>
        </div>
      </dl>
      <p className="q-faint note">{t("recap.year.utc")}</p>
    </>
  );
}

function BusiestWords({ review, month }: { review: YearReview; month: number }) {
  const { t } = useTranslation("usage");
  const day = review.busiestDay;
  const use = day === null ? undefined : review.days[day];
  const tokens = review.months[month]?.tokens ?? 0;
  return (
    <>
      <h3>{t("recap.busiest.title", { month: monthName(review.year, month, "long") })}</h3>
      <p>
        {t("recap.busiest.month", {
          tokens: formatTokens(tokens),
          percent: percentText(tokens, review.tokens),
        })}
      </p>
      {day !== null && use ? (
        <p>
          {t("recap.busiest.day", {
            count: use.turns,
            date: dayName(review.year, day),
            tokens: formatTokens(use.tokens),
          })}
        </p>
      ) : null}
    </>
  );
}

function StreakWords({ review, streak }: { review: YearReview; streak: DaySpan }) {
  const { t } = useTranslation("usage");
  return (
    <>
      <h3>{t("recap.streak.title", { count: spanLength(streak) })}</h3>
      <p>
        {t("recap.streak.span", {
          from: dayName(review.year, streak.from),
          to: dayName(review.year, streak.to),
        })}
      </p>
      <p>{t("recap.streak.active", { count: review.activeDays })}</p>
    </>
  );
}

function ToolsWords({ review }: { review: YearReview }) {
  const { t } = useTranslation("usage");
  const first = review.harnesses[0];
  if (!first) return null;
  return (
    <>
      <h3>{t("recap.tools.title", { name: groupLabel(first.key, "harness") })}</h3>
      <p>{t("recap.tools.body", { percent: percentText(first.tokens, review.tokens) })}</p>
      <h4>{t("breakdown.title.harness")}</h4>
      <ul className="q-recap-rank">
        {review.harnesses.slice(0, HARNESS_ROWS).map((row, index) => (
          <RankRow
            key={row.key}
            name={groupLabel(row.key, "harness")}
            tokens={row.tokens}
            whole={review.tokens}
            color={seriesColor(row.key, index)}
          />
        ))}
      </ul>
      {review.models.length > 0 ? (
        <>
          <h4>{t("breakdown.title.model")}</h4>
          <ul className="q-recap-rank">
            {review.models.slice(0, MODEL_ROWS).map((row, index) => (
              <RankRow
                key={row.key}
                name={row.key}
                tokens={row.tokens}
                whole={review.tokens}
                color={seriesColor(row.key, index)}
              />
            ))}
          </ul>
        </>
      ) : null}
    </>
  );
}

function ComputersWords({ review, status }: { review: YearReview; status: ReadStatus }) {
  const { t } = useTranslation("usage");
  const used = status.counted.filter((entry) => entry.data.turns > 0);
  const rows = [...used].sort((a, b) => b.data.tokens - a.data.tokens);
  return (
    <>
      <h3>{t("recap.computers.title", { count: used.length })}</h3>
      <p>{t("recap.computers.body")}</p>
      <ul className="q-recap-rank">
        {rows.map(({ computer, data }) => (
          <RankRow
            key={computer.key}
            name={computer.name}
            tokens={data.tokens}
            whole={review.tokens}
            color="var(--fg-2)"
          />
        ))}
      </ul>
    </>
  );
}

/** Which computers the numbers leave out, and why. Silent when they leave out none. */
function Coverage({
  status,
  unconnected,
  onRetry,
}: {
  status: ReadStatus;
  unconnected: readonly string[];
  onRetry: () => void;
}) {
  const { t } = useTranslation(["usage", "common"]);
  const names = (list: ReadStatus["offline"]) => formatList(list.map((computer) => computer.name));
  const { reading, offline, failed } = status;
  return (
    <div className="q-recap-coverage" role="status">
      {reading.length > 0 && status.counted.length > 0 ? (
        <p>{t("recap.coverage.reading", { names: names(reading) })}</p>
      ) : null}
      {offline.length > 0 ? (
        <p>{t("recap.coverage.offline", { count: offline.length, names: names(offline) })}</p>
      ) : null}
      {unconnected.length > 0 ? (
        <p>
          {t("recap.coverage.unconnected", {
            count: unconnected.length,
            names: formatList(unconnected),
          })}
        </p>
      ) : null}
      {failed.length > 0 ? (
        <p>
          {t("recap.coverage.failed", { count: failed.length, names: names(failed) })}{" "}
          <button type="button" className="q-link" onClick={onRetry}>
            {t("common:retry")}
          </button>
        </p>
      ) : null}
    </div>
  );
}

/** The walkthrough: one chapter at a time beside a figure that stays put. */
function Story({
  review,
  status,
  total,
  coverage,
  onClose,
}: {
  review: YearReview;
  status: ReadStatus;
  /** Every computer the review is about, the ones left out included. */
  total: number;
  coverage: ReactNode;
  onClose: () => void;
}) {
  const { t } = useTranslation(["usage", "common"]);
  const locale = useActiveLocale();
  const [step, setStep] = useState<Step>("year");
  const [options, setOptions] = useState<CardOptions>(PRIVATE_CARD);

  // A chapter with nothing to tell (no two days in a row, one computer) is left out.
  const steps = useMemo<Step[]>(
    () => [
      "year",
      ...(review.busiestMonth === null ? [] : (["busiest"] as const)),
      ...(review.streak === null ? [] : (["streak"] as const)),
      ...(review.harnesses.length === 0 ? [] : (["tools"] as const)),
      ...(total > 1 ? (["computers"] as const) : []),
      "share",
    ],
    [review, total],
  );
  const index = Math.max(0, steps.indexOf(step));
  const shown = steps[index] ?? "year";
  const last = index === steps.length - 1;

  const settled = status.reading.length === 0;
  const counted = status.counted.length;
  const words = useMemo(() => {
    // The words are in the active language, so they follow it.
    void locale;
    if (shown !== "share" || !settled) return null;
    return cardWords(review, { counted, total }, options);
  }, [shown, settled, review, counted, total, options, locale]);
  const card = useCard(review, words);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const by = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
      if (by === 0 || event.defaultPrevented) return;
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      // A picker, its list and a switch have their own use for the arrows.
      const inControl = "input, [aria-haspopup], [role='listbox'], [role='switch']";
      if (event.target instanceof Element && event.target.closest(inControl)) return;
      const next = steps[index + by];
      if (!next) return;
      event.preventDefault();
      setStep(next);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [steps, index]);

  const highlight =
    shown === "busiest" && review.busiestMonth !== null
      ? monthSpan(review.year, review.busiestMonth)
      : shown === "streak"
        ? review.streak
        : null;

  return (
    <>
      <DialogBody>
        {coverage}
        <div className="q-recap">
          {/* Polite and always mounted, so a chapter is read out when it changes
              while focus stays on Next. */}
          <section className="q-recap-words" aria-live="polite" aria-label={t("recap.chapter")}>
            {shown === "year" ? <YearWords review={review} /> : null}
            {shown === "busiest" && review.busiestMonth !== null ? (
              <BusiestWords review={review} month={review.busiestMonth} />
            ) : null}
            {shown === "streak" && review.streak ? (
              <StreakWords review={review} streak={review.streak} />
            ) : null}
            {shown === "tools" ? <ToolsWords review={review} /> : null}
            {shown === "computers" ? <ComputersWords review={review} status={status} /> : null}
            {shown === "share" ? (
              <ShareWords
                review={review}
                words={words}
                card={card}
                options={options}
                onOptions={setOptions}
              />
            ) : null}
          </section>
          {shown === "share" ? (
            <CardPreview card={card} words={words} />
          ) : (
            <RecapFigure review={review} highlight={highlight} />
          )}
        </div>
      </DialogBody>
      <DialogFooter>
        <span className="q-recap-place num q-faint">
          {t("recap.place", {
            step: formatNumber(index + 1),
            total: formatNumber(steps.length),
          })}
        </span>
        {/* Kept in place and focusable at the start, so focus is never dropped. */}
        <button
          type="button"
          className="q-btn secondary"
          aria-disabled={index === 0}
          onClick={() => {
            const previous = steps[index - 1];
            if (previous) setStep(previous);
          }}
        >
          {t("recap.back")}
        </button>
        <button
          type="button"
          data-autofocus
          className={last ? "q-btn secondary" : "q-btn primary"}
          onClick={() => {
            const next = steps[index + 1];
            if (next) setStep(next);
            else onClose();
          }}
        >
          <SwapLabel labels={[t("recap.next"), t("common:done")]} on={last} />
        </button>
      </DialogFooter>
    </>
  );
}

function Message({ title, body, onRetry }: { title: string; body: string; onRetry?: () => void }) {
  const { t } = useTranslation("common");
  return (
    <div className="q-recap-message">
      <h3>{title}</h3>
      <p>{body}</p>
      {onRetry ? (
        <button type="button" className="q-btn secondary" onClick={onRetry}>
          <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("retry")}
        </button>
      ) : null}
    </div>
  );
}

/** The year in review, over the Usage page. */
export function YearReviewDialog({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation("usage");
  const [now] = useState(() => Date.now());
  const [picked, setPicked] = useState<number | null>(null);
  const [scope, setScope] = useState<MachineKey>(ALL);
  const { computers, unconnected } = useRecapComputers();

  const thisYear = new Date(now).getUTCFullYear();
  const opening = defaultYear(now);
  const earliest = useEarliestYear(computers, thisYear);
  // In January the review opens on last year, unless nothing ran then.
  const year = picked ?? Math.max(opening, earliest ?? opening);
  const oldest = Math.min(year, earliest ?? year);
  const years = Array.from({ length: thisYear - oldest + 1 }, (_, back) => String(thisYear - back));

  const { reads, retry } = useYearReads(computers, year);
  const status = useMemo(
    () =>
      readStatus(
        scope === ALL ? computers : computers.filter((computer) => computer.key === scope),
        reads,
        year,
      ),
    [computers, reads, scope, year],
  );
  const review = useMemo(
    () =>
      combineYears(
        status.counted.map((entry) => entry.data),
        year,
        now,
      ),
    [status, year, now],
  );
  const leftOut = scope === ALL ? unconnected : [];
  const total = scope === ALL ? computers.length + leftOut.length : 1;
  const coverage = <Coverage status={status} unconnected={leftOut} onRetry={retry} />;
  const reading = status.reading.length > 0;

  return (
    <Dialog
      defaultOpen
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent size="xl" className="sm:max-w-240">
        <DialogHeader>
          <div className="q-recap-head">
            <DialogTitle>{t("recap.title")}</DialogTitle>
            <div className="q-recap-pick">
              <ChipSelect
                label={t("recap.yearLabel")}
                value={String(year)}
                options={years.map((value) => ({ value, label: value }))}
                onChange={(value) => setPicked(Number(value))}
              />
              {computers.length > 1 ? (
                <ChipSelect
                  label={t("recap.computersLabel")}
                  value={scope}
                  options={[
                    { value: ALL, label: t("recap.allComputers") },
                    ...computers.map((computer) => ({
                      value: computer.key,
                      label: computer.name,
                    })),
                  ]}
                  onChange={setScope}
                />
              ) : null}
            </div>
          </div>
        </DialogHeader>
        {review.turns > 0 ? (
          <Story
            // Another year, or another computer, starts from its first chapter.
            key={`${year}:${scope}`}
            review={review}
            status={status}
            total={total}
            coverage={coverage}
            onClose={onClose}
          />
        ) : (
          <DialogBody>
            {reading ? (
              <LoadingState label={t("loadingStatus")} bodyClassName="q-recap">
                <span className="q-recap-words">
                  <Skeleton width="80%" height={30} />
                  <Skeleton width="100%" />
                  <Skeleton width="60%" />
                </span>
                <Skeleton className="q-recap-figure" shape="block" height={320} />
              </LoadingState>
            ) : (
              <>
                {coverage}
                {status.counted.length === 0 ? (
                  <Message
                    title={t("recap.none.title")}
                    body={t("recap.none.body")}
                    onRetry={retry}
                  />
                ) : (
                  <Message
                    title={t("recap.empty.title", { year: String(year) })}
                    body={t("recap.empty.body")}
                  />
                )}
              </>
            )}
          </DialogBody>
        )}
      </DialogContent>
    </Dialog>
  );
}
