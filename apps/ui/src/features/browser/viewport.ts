/**
 * Viewport presets for a browser tab (ADR-148).
 *
 * "Fill" gives the page the whole pane. A preset gives it a fixed CSS
 * viewport (a phone, a tablet, a laptop): the native page is sized to it and,
 * when the pane is smaller, shrunk with page zoom, so the page still lays out
 * at the preset's width (its media queries see 390 px on Phone) while it
 * fits the pane. Zoom never goes below a quarter.
 */

export type Viewport = "fill" | "phone" | "tablet" | "desktop";

export const VIEWPORTS: readonly Viewport[] = ["fill", "phone", "tablet", "desktop"];

export const PRESET_SIZES: Record<
  Exclude<Viewport, "fill">,
  { width: number; height: number }
> = {
  phone: { width: 390, height: 844 },
  tablet: { width: 820, height: 1180 },
  desktop: { width: 1440, height: 900 },
};

export type Rect = { x: number; y: number; width: number; height: number };

/** Where the page goes inside `room` (CSS pixels), and its page zoom. */
export type Placement = Rect & { zoom: number };

const MIN_ZOOM = 0.25;

/** Places a tab's page for `viewport` inside the pane's page area. */
export function placePage(room: Rect, viewport: Viewport): Placement {
  const width = Math.max(1, Math.floor(room.width));
  const height = Math.max(1, Math.floor(room.height));
  if (viewport === "fill") return { x: room.x, y: room.y, width, height, zoom: 1 };
  const size = PRESET_SIZES[viewport];
  const scale = Math.max(MIN_ZOOM, Math.min(1, width / size.width, height / size.height));
  const pageWidth = Math.max(1, Math.floor(size.width * scale));
  const pageHeight = Math.max(1, Math.floor(size.height * scale));
  return {
    // Centred across, from the top: the page reads like a device on a desk.
    x: room.x + Math.max(0, Math.floor((width - pageWidth) / 2)),
    y: room.y,
    width: pageWidth,
    height: pageHeight,
    zoom: scale,
  };
}

/** The size a preset shows at, for its label ("390 × 844"). */
export function presetSize(viewport: Viewport): { width: number; height: number } | null {
  return viewport === "fill" ? null : PRESET_SIZES[viewport];
}
