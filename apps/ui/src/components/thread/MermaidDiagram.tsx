import { useEffect, useLayoutEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { cachedDrawing, canDraw, type Drawing, type DrawingTheme } from "@/lib/mermaid/drawings";

/**
 * The drawing of a finished Mermaid block, or `null` while there is none: it
 * is still streaming or being drawn, or it cannot be drawn (ADR-272).
 */
export function useDrawing(source: string, theme: DrawingTheme, streaming: boolean) {
  const wanted = !streaming && canDraw(source);
  // A block drawn before paints as its diagram at once.
  const [drawn, setDrawn] = useState<{ source: string; drawing: Drawing | null }>(() => ({
    source,
    drawing: (wanted && cachedDrawing(source, theme)) || null,
  }));

  useEffect(() => {
    if (!wanted) return;
    let cancelled = false;
    const show = (drawing: Drawing | null) => {
      if (!cancelled) setDrawn({ source, drawing });
    };
    const known = cachedDrawing(source, theme);
    if (known !== undefined) {
      show(known);
      return;
    }
    import("@/lib/mermaid/draw")
      .then(({ drawDiagram }) => drawDiagram(source, theme, () => cancelled))
      .then(show, () => show(null));
    return () => {
      cancelled = true;
    };
  }, [source, theme, wanted]);

  // After a theme change the old drawing stays until the new one is ready.
  return wanted && drawn.source === source ? drawn.drawing : null;
}

/** A diagram shrinks to this much of its size to fit; past that it scrolls. */
const SMALLEST_SCALE = 0.65;

/**
 * A drawing, only ever through `<img>` (ADR-128): there its scripts never run,
 * its links do nothing and it loads nothing.
 */
export function MermaidDiagram({ drawing, onError }: { drawing: Drawing; onError: () => void }) {
  const { t } = useTranslation("thread");
  const [url, setUrl] = useState<string | null>(null);
  const { svg, width, height } = drawing;

  useLayoutEffect(() => {
    const next = URL.createObjectURL(new Blob([svg], { type: "image/svg+xml" }));
    setUrl(next);
    return () => URL.revokeObjectURL(next);
  }, [svg]);

  return (
    // biome-ignore lint/a11y/useSemanticElements: a fieldset is for form fields
    <div
      role="group"
      // biome-ignore lint/a11y/noNoninteractiveTabindex: a scroll area must be reachable by keyboard
      tabIndex={0}
      aria-label={t("diagram.label")}
      className="overflow-x-auto p-2.5"
    >
      {url ? (
        <img
          src={url}
          alt={t("diagram.alt")}
          draggable={false}
          onError={onError}
          className="mx-auto"
          style={{
            display: "block",
            width,
            minWidth: width * SMALLEST_SCALE,
            aspectRatio: `${width} / ${height}`,
          }}
        />
      ) : null}
    </div>
  );
}
