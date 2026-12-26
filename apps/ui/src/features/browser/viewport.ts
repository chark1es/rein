/**
 * Viewport presets for a browser tab (ADR-148).
 *
 * "Fill" gives the page the whole pane. A preset gives it a fixed CSS
 * viewport (a phone, a tablet, a laptop): the native page is sized to it and,
 * when the pane is smaller, shrunk with page zoom, so the page still lays out
 * at the preset's width (its media queries see 390 px on Phone) while it
 * fits the pane. Zoom never goes below a quarter; a page wider than even that
 * fits is cut to the pane, never drawn over the rest of rein. An agent may
 * also turn a preset or ask for a size of its own (ADR-275).
 */

export type Preset = "fill" | "phone" | "tablet" | "desktop";
export type Size = { width: number; height: number };
export type Viewport = Preset | Size;

export const VIEWPORTS: readonly Preset[] = ["fill", "phone", "tablet", "desktop"];

export const PRESET_SIZES: Record<Exclude<Preset, "fill">, Size> = {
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
  const size = typeof viewport === "string" ? PRESET_SIZES[viewport] : viewport;
  const scale = Math.max(MIN_ZOOM, Math.min(1, width / size.width, height / size.height));
  const pageWidth = Math.max(1, Math.min(width, Math.floor(size.width * scale)));
  const pageHeight = Math.max(1, Math.min(height, Math.floor(size.height * scale)));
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
export function presetSize(viewport: Viewport): Size | null {
  if (typeof viewport !== "string") return viewport;
  return viewport === "fill" ? null : PRESET_SIZES[viewport];
}

/** The preset a viewport is, or null for a turned preset or a custom size. */
export function presetOf(viewport: Viewport): Preset | null {
  if (typeof viewport === "string") return viewport;
  const match = VIEWPORTS.find((preset) => {
    const size = presetSize(preset);
    return size?.width === viewport.width && size.height === viewport.height;
  });
  return match ?? null;
}

/**
 * The viewport a resize asks for, from the one a tab has now. Null when only
 * an orientation is given and the tab fills the panel: there is no size to
 * turn.
 */
export function resized(
  now: Viewport,
  ask: {
    preset?: Preset | undefined;
    orientation?: "portrait" | "landscape" | undefined;
    width?: number | undefined;
    height?: number | undefined;
  },
): Viewport | null {
  if (ask.width !== undefined && ask.height !== undefined) {
    const size = { width: ask.width, height: ask.height };
    return presetOf(size) ?? size;
  }
  const base = ask.preset ?? now;
  if (!ask.orientation) return base;
  const size = presetSize(base);
  if (!size) return null;
  const short = Math.min(size.width, size.height);
  const long = Math.max(size.width, size.height);
  const turned =
    ask.orientation === "portrait"
      ? { width: short, height: long }
      : { width: long, height: short };
  return presetOf(turned) ?? turned;
}
