/**
 * Multi-select shared by the Skills page's two lists: installed and moved
 * aside.
 */
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";

import type { ProtoError } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { joinSentences } from "@/lib/i18n/sentences";

/** How many names a bulk confirmation spells out. */
export const NAME_LIMIT = 5;

export const checkStyle = "phone:mx-1 phone:size-5";

/**
 * The selection after the row at `index` is ticked or unticked. With `range`,
 * every row from the last one clicked (`anchor`) to this one follows it.
 */
export function toggleRows(
  visible: string[],
  chosen: string[],
  anchor: string | null,
  index: number,
  range: boolean,
): Set<string> {
  const next = new Set(chosen);
  const id = visible[index];
  if (id === undefined) return next;
  const from = range && anchor !== null ? visible.indexOf(anchor) : -1;
  const start = from < 0 ? index : from;
  const add = !next.has(id);
  for (const row of visible.slice(Math.min(start, index), Math.max(start, index) + 1)) {
    if (add) next.add(row);
    else next.delete(row);
  }
  return next;
}

/** Lists holding a selection, the one changed last at the end. */
const holders: { current: () => void }[] = [];

function onEscape(event: KeyboardEvent) {
  if (
    event.key !== "Escape" ||
    event.defaultPrevented ||
    event.isComposing ||
    event.metaKey ||
    event.ctrlKey
  )
    return;
  // Settings handles Escape on window. Let any overlaid dialog go first.
  if (document.querySelector("[role=dialog], [role=alertdialog], [role=menu], [role=listbox]"))
    return;
  const holder = holders.at(-1);
  if (!holder) return;
  event.preventDefault();
  holder.current();
}

/**
 * Escape clears one list per press: the one whose selection changed last.
 * `stamp` is what changes with the selection.
 */
export function useEscapeClears(active: boolean, stamp: unknown, clear: () => void): void {
  const latest = useRef(clear);
  useEffect(() => {
    latest.current = clear;
  });
  // biome-ignore lint/correctness/useExhaustiveDependencies: a changed selection moves this list to the top.
  useEffect(() => {
    if (!active) return;
    if (!holders.length) document.addEventListener("keydown", onEscape);
    holders.push(latest);
    return () => {
      holders.splice(holders.indexOf(latest), 1);
      if (!holders.length) document.removeEventListener("keydown", onEscape);
    };
  }, [active, stamp]);
}

/** What a batch could not do, row by row. */
export function BulkErrors({
  summary,
  failures,
}: {
  summary: string;
  failures: { id: string; name: string; error: ProtoError }[];
}) {
  const { t } = useTranslation("library");
  return (
    <div
      role="alert"
      className="q-banner err max-h-40 w-full items-start! overflow-auto wrap-anywhere mx-0!"
    >
      <div>
        <strong>{summary}</strong>
        <ul>
          {failures.map(({ id, name, error }) => {
            const { message, hint } = errorWords(error);
            return (
              <li key={id}>
                {t("skills.bulk.reason", { name, reason: joinSentences([message, hint]) })}
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}
