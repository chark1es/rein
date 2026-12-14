/**
 * Colour maths for themes (ADR-150): parsing the two forms rein's tokens use
 * (`#rrggbb` and `oklch(L C H)`), mixing in OKLab, and WCAG 2.x contrast.
 *
 * Kept free of the DOM so the contrast tests, the theme editor and the
 * terminal palette all compute the same numbers.
 */

/** A colour in OKLCH: lightness 0–1, chroma, hue in degrees. */
export type Oklch = { l: number; c: number; h: number };

const HEX = /^#([0-9a-f]{6})$/i;
const OKLCH = /^oklch\(\s*([\d.]+)\s+([\d.]+)\s+([\d.]+)\s*\)$/i;

/** Whether `value` is a plain `#rrggbb` colour, the only form a custom theme stores. */
export function isHex(value: unknown): value is string {
  return typeof value === "string" && HEX.test(value);
}

/** Parses `#rrggbb` or `oklch(L C H)`; anything else is `null`. */
export function parseColor(value: string): Oklch | null {
  const text = value.trim();
  const hex = HEX.exec(text);
  if (hex) {
    const n = Number.parseInt(hex[1] as string, 16);
    return srgbToOklch([(n >> 16) & 255, (n >> 8) & 255, n & 255].map((v) => v / 255));
  }
  const ok = OKLCH.exec(text);
  if (ok) return { l: Number(ok[1]), c: Number(ok[2]), h: Number(ok[3]) };
  return null;
}

/** The token form: `oklch(0.54 0.18 258)`, rounded so CSS stays readable. */
export function formatOklch({ l, c, h }: Oklch): string {
  const round = (value: number, digits: number) => Number(value.toFixed(digits));
  return `oklch(${round(clamp(l, 0, 1), 4)} ${round(Math.max(0, c), 4)} ${round(((h % 360) + 360) % 360, 2)})`;
}

function clamp(value: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, value));
}

function toLab({ l, c, h }: Oklch): [number, number, number] {
  const rad = (h * Math.PI) / 180;
  return [l, c * Math.cos(rad), c * Math.sin(rad)];
}

function fromLab([l, a, b]: [number, number, number]): Oklch {
  const c = Math.hypot(a, b);
  const h = c < 1e-6 ? 0 : ((Math.atan2(b, a) * 180) / Math.PI + 360) % 360;
  return { l, c, h };
}

/**
 * The colour `t` of the way from `from` to `to`, in OKLab. `t` may be
 * negative to step away from `to` (a raised surface one step lighter than
 * the page in a light theme); lightness is clamped to 0–1.
 */
export function mix(from: Oklch, to: Oklch, t: number): Oklch {
  const a = toLab(from);
  const b = toLab(to);
  const out = fromLab([
    a[0] + (b[0] - a[0]) * t,
    a[1] + (b[1] - a[1]) * t,
    a[2] + (b[2] - a[2]) * t,
  ]);
  return { ...out, l: clamp(out.l, 0, 1) };
}

/** OKLCH to gamma-encoded sRGB 0–1, clipped to the gamut as a browser does. */
export function oklchToSrgb(color: Oklch): [number, number, number] {
  const [l, a, b] = toLab(color);
  const lp = (l + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const mp = (l - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const sp = (l - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const linear = [
    4.0767416621 * lp - 3.3077115913 * mp + 0.2309699292 * sp,
    -1.2684380046 * lp + 2.6097574011 * mp - 0.3413193965 * sp,
    -0.0041960863 * lp - 0.7034186147 * mp + 1.707614701 * sp,
  ];
  return linear.map((x) => {
    const v = clamp(x, 0, 1);
    return v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
  }) as [number, number, number];
}

function srgbToOklch(rgb: number[]): Oklch {
  const [r, g, b] = rgb.map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4)) as [
    number,
    number,
    number,
  ];
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return fromLab([
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ]);
}

/** `#rrggbb` for a colour, for places that cannot read oklch (theme-color, xterm). */
export function toHex(color: Oklch): string {
  return `#${oklchToSrgb(color)
    .map((v) =>
      Math.round(v * 255)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

/** WCAG 2.x relative luminance. */
export function luminance(color: Oklch): number {
  const [r, g, b] = oklchToSrgb(color).map((v) =>
    v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4,
  ) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG 2.x contrast ratio between two colours, 1–21. */
export function contrast(a: Oklch, b: Oklch): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

/** The lowest contrast `color` has against any colour in `against`. */
export function weakest(color: Oklch, against: Oklch[]): number {
  return Math.min(...against.map((other) => contrast(color, other)));
}

/**
 * Walks `color` in lightness, a step at a time, one way (`+1` lighter, `-1`
 * darker) until it clears `target` against every colour in `against`, or
 * the end of the range. Chroma eases off as it goes, so it never leaves the
 * gamut. Returns the first colour that clears, or the best one passed.
 */
function walk(color: Oklch, against: Oklch[], target: number, way: 1 | -1) {
  let out = color;
  let best = color;
  let bestScore = weakest(color, against);
  for (let step = 0; step < 101; step++) {
    const score = weakest(out, against);
    if (score >= target) return { color: out, ok: true };
    if (score > bestScore) {
      best = out;
      bestScore = score;
    }
    if ((way > 0 && out.l >= 1) || (way < 0 && out.l <= 0)) break;
    out = { ...out, l: Math.min(1, Math.max(0, out.l + way * 0.01)), c: out.c * 0.985 };
  }
  return { color: best, ok: false };
}

/**
 * `color`, moved in lightness until it reaches `floor` against every colour
 * in `against`. It tries toward ink first (darker on a light page, lighter on
 * a dark one), then the other way, since a mid-grey page can need text
 * lighter than itself. When neither way gets there, the colour that reads
 * best is returned, and `deriveTheme` reports the shortfall.
 */
export function lift(color: Oklch, against: Oklch[], floor: number, darkPage: boolean): Oklch {
  const target = floor + 0.05;
  if (weakest(color, against) >= target) return color;
  const first = walk(color, against, target, darkPage ? 1 : -1);
  if (first.ok) return first.color;
  const second = walk(color, against, target, darkPage ? -1 : 1);
  if (second.ok) return second.color;
  return weakest(first.color, against) >= weakest(second.color, against)
    ? first.color
    : second.color;
}
