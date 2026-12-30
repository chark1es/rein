import { cn } from "@/lib/utils";

/**
 * A label that changes in place (ADR-299): "Save" and "Saving…", "Copy" and
 * "Copied". Every label the control can show is laid out in one grid cell
 * (`.q-swap`, quiet.css), so the control keeps the width of the longest one in
 * the reader's language and what stands beside it never moves.
 *
 * `labels` are all of them, the resting one first; `on` picks the one shown:
 * `false` or 0 the first, `true` or 1 the second. The others take room only.
 * Their words are drawn by CSS from an attribute, so they are not in the
 * page's text: a screen reader, find in page and a copy get the one label.
 *
 * Use it for every button whose words depend on state;
 * `swapLabel.test.ts` fails on a new one that does not.
 */
export function SwapLabel({
  labels,
  on = 0,
  className,
}: {
  labels: readonly string[];
  on?: number | boolean;
  className?: string;
}) {
  const shown = labels[Number(on)] ?? labels[0] ?? "";
  const others = [...new Set(labels)].filter((label) => label !== shown);
  return (
    <span className={cn("q-swap q-swap-label", className)}>
      <span className="q-swap-i" data-on>
        {shown}
      </span>
      {others.map((label) => (
        <span key={label} className="q-swap-i" data-text={label} aria-hidden />
      ))}
    </span>
  );
}

/**
 * The same for words that wrap: a hint or a note that says something else once
 * an answer is in. It is as tall as the longest of `texts`, so nothing under it
 * moves when it changes. `on` is `null` until it is known which one is true: the
 * room of the same words stands empty, so it is right in every language, at every
 * width and with a larger font, which bars are not.
 */
export function SwapText({ texts, on }: { texts: readonly string[]; on: number | boolean | null }) {
  return (
    <SwapLabel
      labels={on === null ? ["", ...texts] : texts}
      on={on ?? 0}
      className="q-swap-lines"
    />
  );
}

/** The room of words that will follow others on the same line once they are known. */
export function TextRoom({ text }: { text: string }) {
  return <span className="q-swap-i" data-text={text} aria-hidden />;
}
