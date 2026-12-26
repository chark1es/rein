/**
 * Mermaid itself, configured for text rein does not trust (ADR-272). Runs in
 * `mermaid.worker.ts` only; a module of its own so tests can call it.
 */
import mermaid, { type InitializeConfig } from "mermaid";

import { DIAGRAM_MAX_CHARS, type Drawing, type DrawingTheme } from "./drawings";

/** An SVG longer than this, or a side longer than this, is not shown. */
const MAX_SVG_CHARS = 1_000_000;
const MAX_SIDE = 10_000;

function configFor(theme: DrawingTheme): InitializeConfig {
  return {
    securityLevel: "strict",
    theme: theme === "dark" ? "dark" : "default",
    // An SVG inside <img> cannot use the page's web fonts, so measure and draw
    // with one the system has.
    fontFamily: 'system-ui, -apple-system, "Segoe UI", Roboto, sans-serif',
    // Plain colours: the variables' `color(from …)` needs a newer webview than
    // the oldest rein runs in, where text would turn black.
    output: { cssVariables: false },
    limits: { maxSourceLength: DIAGRAM_MAX_CHARS, maxOutputLength: MAX_SVG_CHARS },
  };
}

/** Fetches the code for this source's kind of diagram. Rejects when it cannot be named or loaded. */
export async function loadDiagram(source: string): Promise<void> {
  await mermaid.preload({ types: [mermaid.detectType(source)] });
}

/**
 * Draws `source`, or answers `null` when Mermaid refuses it (a syntax error, an
 * unknown kind, a limit). Rejects on anything else, which may work next time.
 */
export async function renderDiagram(source: string, theme: DrawingTheme): Promise<Drawing | null> {
  try {
    const { svg, width, height } = await mermaid.render("diagram", source, {
      config: configFor(theme),
    });
    const drawable = [width, height].every((side) => side > 0 && side <= MAX_SIDE);
    return drawable ? { svg, width, height } : null;
  } catch (error) {
    const code = (error as { code?: unknown }).code;
    if (code === "INTERNAL" || code === "NOT_LOADED" || code === undefined) throw error;
    return null;
  }
}
