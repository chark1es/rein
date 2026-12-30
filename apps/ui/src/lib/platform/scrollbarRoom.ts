/**
 * How much room a scrollbar takes in a scroller, as `--scrollbar` on the root:
 * about 11px where the system draws classic bars (Windows, most Linux
 * desktops, macOS with a mouse), 0 where they overlay (phones, a trackpad).
 *
 * The scrollers with centred content reserve that room on both sides
 * (`scrollbar-gutter`, quiet.css), so a page never slides sideways when its
 * content passes the fold. Their padding gives the same width back through
 * `--bar-room` (tokens.css), which keeps the column on the composer's and the
 * page header's edges. CSS alone cannot tell the two kinds of bar apart.
 *
 * A hidden scroller is watched, since the width changes while the app is open:
 * page zoom, moving to another display, or plugging a mouse into a Mac.
 */
export function bootScrollbarRoom(): void {
  if (typeof document === "undefined" || typeof ResizeObserver === "undefined") return;
  const probe = document.createElement("div");
  probe.setAttribute("aria-hidden", "true");
  probe.style.cssText =
    "position:fixed;top:0;left:0;width:60px;height:60px;overflow:scroll;visibility:hidden;pointer-events:none;contain:strict";
  const inside = document.createElement("div");
  inside.style.height = "100%";
  probe.append(inside);
  document.body.append(probe);
  let shown = -1;
  const measure = () => {
    const taken = probe.getBoundingClientRect().width - inside.getBoundingClientRect().width;
    if (taken === shown || taken < 0) return;
    shown = taken;
    document.documentElement.style.setProperty("--scrollbar", `${taken}px`);
  };
  measure();
  new ResizeObserver(measure).observe(inside);
}
