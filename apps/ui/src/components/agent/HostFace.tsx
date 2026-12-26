import { _posed } from "blobatar/internal";
import { type CSSProperties, useMemo } from "react";

import type { MachineColor } from "@/gen";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
import { cn } from "@/lib/utils";
import { faceCenter } from "./faceCenter";
import "./hostFace.css";

/** The widest shapes reach 46 from their middle; this keeps them clear of the
 *  ring around the chosen host. */
const FRAME = 96;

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
  // Framed around the shape itself, so it sits in the middle of the ring that
  // marks the chosen host and level with the name beside it.
  const viewBox = useMemo(() => {
    const { x, y } = faceCenter(face.marks);
    return `${(x - FRAME / 2).toFixed(2)} ${(y - FRAME / 2).toFixed(2)} ${FRAME} ${FRAME}`;
  }, [face]);
  return (
    <svg
      viewBox={viewBox}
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
