import type { CSSProperties } from "react";

import type { MachineColor } from "@/gen";
import { useApp } from "@/lib/store/appStore";
import { type MachineKey, machineOfRow } from "@/lib/store/machines";
import { useAppearance } from "@/lib/theme/appearance";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";

/**
 * A computer's colour (ADR-150): a small rounded square beside its name.
 * Decorative, since the name next to it carries the meaning; nothing renders
 * for a computer with no colour.
 */
export function MachineMark({
  color,
  className,
}: {
  color: MachineColor | null | undefined;
  className?: string;
}) {
  if (!color) return null;
  return (
    <span
      className={className ? `q-mc ${className}` : "q-mc"}
      data-color={color}
      style={{ "--mc": MACHINE_COLORS[color] } as CSSProperties}
      aria-hidden="true"
    />
  );
}

/** The colour a connected (or remembered) computer wears, or `null`. */
export function useMachineColor(key: MachineKey | null | undefined): MachineColor | null {
  return useApp((state) => (key ? (state.machines[key]?.color ?? null) : null));
}

/**
 * The style that tints the title bar with the open thread's computer colour,
 * when the person turned the tint on (ADR-150); `undefined` otherwise.
 */
export function useTitlebarTint(): CSSProperties | undefined {
  const { titlebarTint } = useAppearance();
  const color = useApp((state) => {
    const route = state.ui.route;
    if (route.kind !== "thread") return null;
    const key = machineOfRow(route.threadId, state.focus);
    return key ? (state.machines[key]?.color ?? null) : null;
  });
  if (!titlebarTint || !color) return undefined;
  return { "--mc": MACHINE_COLORS[color] } as CSSProperties;
}
