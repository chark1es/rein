/** How Settings words a host's way in, round trip and last sighting. */
import { formatNumber, i18n } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";

export function pathLabel(transport: string): string {
  if (transport === "tailscale") return "Tailscale";
  if (transport === "relay") return i18n.t("settings:hosts.path.relay");
  return i18n.t("settings:hosts.path.direct");
}

export function latencyText(ms: number | null | undefined): string {
  return typeof ms === "number" && Number.isFinite(ms)
    ? formatNumber(Math.round(ms), { style: "unit", unit: "millisecond", unitDisplay: "short" })
    : "—";
}

export function relativeSeen(iso: string | null | undefined, now: number): string {
  if (!iso) return i18n.t("settings:about.never");
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return "—";
  if (now - then < 60_000) return i18n.t("settings:about.justNow");
  return formatRelativeTime(then, now);
}
