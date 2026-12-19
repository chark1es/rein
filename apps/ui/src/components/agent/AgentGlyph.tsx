import { Check, CircleCheck, CircleX, Clock, Hourglass, Pause, WifiOff } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import {
  MODE_FRAMES,
  type ModeOpts,
  type OrbState,
  paintFrame,
  resolvePreset,
} from "thinking-orbs/engine";

import { usePrefersReducedMotion } from "@/hooks/use-media-query";
import type { AgentGlyphSpec } from "@/lib/agent";
import { cn } from "@/lib/utils";
import { animateOrb, onOrbThemeChange, orbIsDark } from "./orbTicker";

/** The orb's tuned design: drawn at 20 px and shown at the glyph's size. */
const ORB_DESIGN = 20;

/**
 * `thinking-orbs`' orb, drawn with its engine on rein's shared clock
 * (orbTicker.ts) instead of a repaint loop of its own per orb. Reduced motion
 * and a paused orb show one still frame, as the package's component does.
 */
function OrbCanvas({
  state,
  speed = 1,
  paused = false,
  opts,
  size,
  label,
  title,
}: {
  state: OrbState;
  speed?: number | undefined;
  paused?: boolean | undefined;
  opts?: ModeOpts | undefined;
  size: number;
  /** Set when no adjacent word names the state. */
  label?: string | undefined;
  title: string;
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  const reduced = usePrefersReducedMotion();
  // The ink, set when a theme attribute or the system scheme change gives the
  // orb a different one; null until then, so the first frame reads it from
  // the page. A class change elsewhere in the app leaves it as it is, so the
  // orb is not set up again.
  const [dark, setDark] = useState<boolean | null>(null);
  const drawnDark = useRef<boolean | null>(null);
  const optsKey = opts ? JSON.stringify(opts) : "";

  useEffect(
    () =>
      onOrbThemeChange(() => {
        const next = orbIsDark(ref.current);
        if (next !== drawnDark.current) setDark(next);
      }),
    [],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: `optsKey` stands for `opts`, a new object each render
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    const dpr = Math.min(2, (typeof devicePixelRatio !== "undefined" && devicePixelRatio) || 1);
    canvas.width = Math.round(ORB_DESIGN * dpr);
    canvas.height = Math.round(ORB_DESIGN * dpr);
    const context = canvas.getContext("2d");
    if (!context) return;
    const ink = dark ?? orbIsDark(canvas);
    drawnDark.current = ink;
    const preset = resolvePreset(state, ORB_DESIGN);
    const frameOpts = opts ? { ...preset.opts, ...opts } : preset.opts;
    const frameAt = MODE_FRAMES[preset.mode];
    const rate = preset.speed * speed;
    const draw = (seconds: number) => {
      context.setTransform(dpr, 0, 0, dpr, 0, 0);
      context.clearRect(0, 0, ORB_DESIGN, ORB_DESIGN);
      paintFrame(context, frameAt(ORB_DESIGN, seconds, frameOpts), ink);
    };
    if (reduced) {
      draw(0.6);
      return;
    }
    if (paused) {
      draw((performance.now() / 1_000) * rate);
      return;
    }
    return animateOrb(canvas, (seconds) => draw(seconds * rate));
  }, [state, speed, paused, reduced, dark, optsKey]);

  return (
    <canvas
      ref={ref}
      {...(label !== undefined ? { role: "img", "aria-label": label } : {})}
      title={title}
      style={{ width: size, height: size, display: "block" }}
    />
  );
}

type AgentGlyphProps = {
  glyph: AgentGlyphSpec;
  size?: number;
  className?: string;
  /** Set when no adjacent word names the state. */
  labelled?: boolean;
  title?: string;
};

export function AgentGlyph({
  glyph,
  size = 14,
  className,
  labelled = false,
  title,
}: AgentGlyphProps) {
  if (glyph.kind === "you") {
    return (
      <span
        className={cn("inline-flex shrink-0 items-center justify-center", className)}
        style={{ width: size, height: size }}
        aria-hidden={labelled ? undefined : true}
        {...(labelled ? { role: "img", "aria-label": title ?? glyph.label } : {})}
        title={title ?? glyph.label}
      >
        <span className="q-dot you" aria-hidden />
      </span>
    );
  }

  if (glyph.kind === "orb") {
    return (
      <span
        className={cn("inline-flex shrink-0 items-center justify-center", className)}
        style={{ width: size, height: size }}
        aria-hidden={labelled ? undefined : true}
      >
        <OrbCanvas
          state={glyph.state}
          speed={glyph.speed}
          paused={glyph.paused}
          opts={glyph.opts}
          size={size}
          label={labelled ? (title ?? glyph.label) : undefined}
          title={title ?? glyph.label}
        />
      </span>
    );
  }

  const iconSize = Math.max(10, Math.round(size));
  const Icon =
    glyph.kind === "check"
      ? glyph.dim
        ? Check
        : CircleCheck
      : glyph.kind === "offline"
        ? WifiOff
        : glyph.kind === "limit"
          ? Clock
          : glyph.kind === "pause"
            ? Pause
            : glyph.kind === "waiting"
              ? Hourglass
              : CircleX;

  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center",
        glyph.kind === "check" && (glyph.dim ? "q-faint" : "q-muted"),
        glyph.kind === "strike" && "q-danger",
        glyph.kind === "limit" && "q-warn",
        glyph.kind === "pause" && "q-warn",
        glyph.kind === "waiting" && "q-muted",
        glyph.kind === "offline" && "q-danger",
        className,
      )}
      style={{ width: size, height: size }}
      {...(labelled
        ? { role: "img", "aria-label": title ?? glyph.label }
        : { "aria-hidden": true })}
      title={title ?? glyph.label}
    >
      <Icon size={iconSize} strokeWidth={1.5} aria-hidden />
    </span>
  );
}
