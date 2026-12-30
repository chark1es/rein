import { useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { formatTokens } from "@/lib/format";
import { formatNumber } from "@/lib/i18n";

import { type DaySpan, monthSpan, type YearReview } from "./recapData";
import { monthName } from "./recapWords";
import { centrePath, RIBBON, ribbonPath } from "./ribbon";

const MONTHS = Array.from({ length: 12 }, (_, month) => month);

/**
 * The year as one strap, a row a month, thicker on days that used more
 * tokens. It stays put through the whole walkthrough; each chapter only
 * lights the days it is about. Graphite is the agents' work, and blue is what
 * the chapter says about the person's own year (DESIGN.md, "Blue means you").
 */
function Ribbon({ review, highlight }: { review: YearReview; highlight: DaySpan | null }) {
  const { t } = useTranslation("usage");
  const last = review.days.length - 1;
  return (
    <div className="q-recap-ribbon">
      <div className="q-recap-months" aria-hidden>
        {MONTHS.map((month) => (
          <span key={month}>{monthName(review.year, month, "short")}</span>
        ))}
      </div>
      <svg
        viewBox={`0 0 ${RIBBON.width} ${RIBBON.height}`}
        role="img"
        aria-label={t("recap.figure.label", { year: String(review.year) })}
      >
        {review.lastDay < last ? (
          <path
            className="rest"
            d={centrePath(review, { from: review.lastDay + 1, to: last })}
            fill="none"
          />
        ) : null}
        <path
          className={highlight ? "strap dim" : "strap"}
          d={ribbonPath(review, { from: 0, to: review.lastDay })}
        />
        {highlight ? (
          // A new key per span, so each chapter's days fade in afresh.
          <path
            key={`${highlight.from}-${highlight.to}`}
            className="lit"
            d={ribbonPath(review, highlight)}
          />
        ) : null}
      </svg>
    </div>
  );
}

function MonthTable({ review }: { review: YearReview }) {
  const { t } = useTranslation("usage");
  const months = MONTHS.filter((month) => monthSpan(review.year, month).from <= review.lastDay);
  return (
    <table className="q-recap-table">
      <thead>
        <tr>
          <th scope="col">{t("recap.figure.month")}</th>
          <th scope="col">{t("recap.facts.tokens")}</th>
          <th scope="col">{t("recap.figure.turns")}</th>
          <th scope="col">{t("recap.facts.activeDays")}</th>
        </tr>
      </thead>
      <tbody>
        {months.map((month) => {
          const use = review.months[month];
          return (
            <tr key={month}>
              <th scope="row">{monthName(review.year, month, "long")}</th>
              <td className="num">{formatTokens(use?.tokens ?? 0)}</td>
              <td className="num">{formatNumber(use?.turns ?? 0)}</td>
              <td className="num">{formatNumber(use?.activeDays ?? 0)}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

export function RecapFigure({
  review,
  highlight,
}: {
  review: YearReview;
  highlight: DaySpan | null;
}) {
  const { t } = useTranslation("usage");
  const [table, setTable] = useState(false);
  return (
    <div className="q-recap-figure">
      {table ? <MonthTable review={review} /> : <Ribbon review={review} highlight={highlight} />}
      <button type="button" className="q-btn ghost" onClick={() => setTable(!table)}>
        <SwapLabel labels={[t("chart.viewTable"), t("chart.viewChart")]} on={table} />
      </button>
    </div>
  );
}
