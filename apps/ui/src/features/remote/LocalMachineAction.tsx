/**
 * The way back to the daemon on this machine.
 *
 * The boot transport follows the stored `ActiveRemote`, but the machine list
 * comes from the relay. Offline, that list is empty, so any affordance that
 * read the machine name from `machines` disappeared exactly when it was
 * needed. The stored descriptor always has the name; this action reads it and
 * brings this computer's own daemon to the front, keeping the remote one
 * connected (ADR-115), or removes the remote one from this device.
 */

import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { cn } from "@/lib/utils";
import { bringThisComputerToFront, forgetMachine, useRemote } from "./remoteStore";

/** The stored remote's name, independent of whether `machines` has loaded. */
export function useStoredRemoteName(): string | null {
  return useRemote((state) => state.active?.machineName ?? null);
}

export function UseThisMachineButton({
  machineName,
  verb = "use",
  compact = false,
  onUseLocal,
  className,
}: {
  /** Defaults to the stored active remote; renders nothing when neither exists. */
  machineName?: string | null;
  /** `disconnect` names the machine in the label, as the hosts menu does. */
  verb?: "use" | "disconnect";
  /** Terser label for the narrow offline strip; the full sentence stays in the title. */
  compact?: boolean;
  onUseLocal?: () => void;
  className?: string;
}) {
  const { t } = useTranslation("shell", { keyPrefix: "localMachine" });
  const stored = useStoredRemoteName();
  const name = machineName ?? stored;
  if (!name) return null;
  // The mobile shell has no local daemon (apps/mobile/src-tauri/src/lib.rs),
  // nor does the hosted web app (ADR-098), so "use this machine" would point
  // at nothing. Offer only the honest disconnect: drop the remote and stay
  // offline until another machine is picked.
  const mobile = !hasLocalDaemon();
  const disconnect = mobile || verb === "disconnect";
  // The desktop keeps every computer connected (ADR-115): using this one
  // brings it to the front and leaves the other connected; disconnecting
  // removes the other from this device.
  const act = onUseLocal ?? (disconnect ? () => forgetMachine() : bringThisComputerToFront);
  const label = mobile
    ? t("disconnect")
    : verb === "disconnect"
      ? t("disconnectFrom", { name })
      : compact
        ? t("useLocal")
        : t("useThis");
  // WCAG 2.5.3: the accessible name must contain the visible label. The longer
  // explanation stays in the title, which screen readers expose as a
  // description rather than replacing the name.
  const ariaLabel = disconnect
    ? t("disconnectFrom", { name })
    : compact
      ? t("useLocalLabel", { name })
      : t("useThisLabel", { name });
  return (
    <Tip
      label={mobile ? t("mobileTitle", { name }) : t("desktopTitle", { name })}
      type="description"
    >
      <button
        type="button"
        className={cn("q-btn ghost", className)}
        style={{ height: 24 }}
        aria-label={ariaLabel}
        onClick={act}
      >
        {label}
      </button>
    </Tip>
  );
}
