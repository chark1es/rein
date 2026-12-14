import type { MachineColor } from "@/gen";

/**
 * The colours a computer can wear (ADR-150), as one mid-lightness value each
 * that stays visible (3:1, a non-text mark) on the page and the sidebar of
 * every built-in theme, light and dark; the contrast test checks it. None is
 * blue, amber, green or red: those mean "you" and the three status states.
 * The mark is a small rounded square, never a dot, so it does not read as a
 * status dot either.
 */
export const MACHINE_COLORS: Record<MachineColor, string> = {
  graphite: "oklch(0.6 0.012 260)",
  teal: "oklch(0.585 0.1 195)",
  moss: "oklch(0.585 0.11 128)",
  violet: "oklch(0.6 0.13 305)",
  rose: "oklch(0.6 0.14 355)",
  copper: "oklch(0.6 0.11 50)",
};

export const MACHINE_COLOR_ORDER: readonly MachineColor[] = [
  "graphite",
  "teal",
  "moss",
  "violet",
  "rose",
  "copper",
];
