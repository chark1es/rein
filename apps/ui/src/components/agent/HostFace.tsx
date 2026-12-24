import { _posed } from "blobatar/internal";
import { type CSSProperties, useMemo } from "react";

import type { MachineColor } from "@/gen";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
import { cn } from "@/lib/utils";
import "./hostFace.css";

/** Awake answers; asleep is not answering now; off was switched off by the person. */
export type HostMood = "awake" | "asleep" | "off";

/**
 * A host's face, large, where the host itself is the subject (ADR-232): the
 * host map and the version line. It is the avatar `EntityAvatar` draws for
 * the same seed, shape and eyes unchanged, as inline SVG so it can wear the
 * computer's colour (ADR-150) and close its eyes while the host is away.
 *
 * Always decorative: its name and state are in words beside it.
 */
export function HostFace({
  seed,
  color = null,
  mood = "awake",
  size,
  className,
}: {
  seed: string;
  color?: MachineColor | null;
  mood?: HostMood;
  /** Left out, the stylesheet sizes it. */
  size?: number;
  className?: string;
}) {
  const face = useMemo(() => _posed(seed, { background: false }), [seed]);
  return (
    <svg
      // The shapes are drawn 70 to 85 wide on a 100 grid; this trims the rest.
      viewBox="8 8 84 84"
      width={size}
      height={size}
      className={cn("q-face", className)}
      data-mood={mood}
      data-colored={color ? true : undefined}
      style={
        {
          "--face": color ? MACHINE_COLORS[color] : face.fill.head,
          "--eye": color ? "oklch(0.17 0.01 260)" : face.fill.eye,
        } as CSSProperties
      }
      aria-hidden="true"
      focusable="false"
    >
      <g className="body">
        {face.marks.map((mark, index) =>
          mark.kind === "path" ? (
            // biome-ignore lint/suspicious/noArrayIndexKey: a seed's marks never change order
            <path key={index} d={mark.d} />
          ) : (
            // biome-ignore lint/suspicious/noArrayIndexKey: a seed's marks never change order
            <circle key={index} cx={mark.cx} cy={mark.cy} r={mark.r} />
          ),
        )}
      </g>
      <g className="eyes">
        {mood === "awake"
          ? face.eyes.map((eye) => <path key={eye.d} d={eye.d} />)
          : face.eyeFrames.map(({ cx, cy }) => (
              <path key={cx} className="lid" d={`M${cx - 5} ${cy}q5 4.5 10 0`} />
            ))}
      </g>
    </svg>
  );
}
