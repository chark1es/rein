import { CheckIcon, CircleAlertIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { BusyIcon } from "@/components/common/BusyIcon";
import { Tip } from "@/components/ui/tooltip";

import { HARNESS_LABELS } from "@/lib/entities";

import {
  dismissHarnessActivity,
  ensureHarnessActivity,
  type HarnessActivity,
  useHarnessActivity,
} from "./harnessActivity";

type PillKey =
  | "harnessPill.several"
  | "harnessPill.installing"
  | "harnessPill.updating"
  | "harnessPill.installed"
  | "harnessPill.updated"
  | "harnessPill.upToDate"
  | "harnessPill.installFailed"
  | "harnessPill.updateFailed"
  | "harnessPill.stillOutdated"
  | "harnessPill.lost";

/** The pill's one line (a `shell` key and its harness), or `null` when there is nothing to show. */
export function harnessPill(
  activity: HarnessActivity,
): { key: PillKey; harness: string; tone: "running" | "done" | "failed" } | null {
  const [first, ...rest] = activity.running;
  if (first) {
    const harness = HARNESS_LABELS[first.harness];
    if (rest.length > 0) return { key: "harnessPill.several", harness, tone: "running" };
    const key = first.kind === "install" ? "harnessPill.installing" : "harnessPill.updating";
    return { key, harness, tone: "running" };
  }
  const last = activity.last;
  if (!last) return null;
  const harness = HARNESS_LABELS[last.harness];
  if (last.ok) {
    if (last.end === "current") return { key: "harnessPill.upToDate", harness, tone: "done" };
    const key = last.kind === "install" ? "harnessPill.installed" : "harnessPill.updated";
    return { key, harness, tone: "done" };
  }
  if (last.end === "outdated") return { key: "harnessPill.stillOutdated", harness, tone: "failed" };
  if (last.end === "lost") return { key: "harnessPill.lost", harness, tone: "failed" };
  const key = last.kind === "install" ? "harnessPill.installFailed" : "harnessPill.updateFailed";
  return { key, harness, tone: "failed" };
}

/**
 * Harness updates and installs on the computer in front, at the bottom of
 * the sidebar (ADR-161), like T3 Code's provider update pill: quiet, no new
 * colours, and a click opens Settings → Harnesses with the log.
 */
export function SidebarHarnessPill({ onOpen }: { onOpen: () => void }) {
  const { t } = useTranslation("shell");
  useEffect(() => ensureHarnessActivity(), []);
  const activity = useHarnessActivity();
  const pill = harnessPill(activity);
  if (!pill) return null;
  const text = t(pill.key, { harness: pill.harness });
  return (
    <div className="q-upd" role="status" aria-live="polite">
      <Tip label={t("harnessPill.open")} type="description">
        <button
          type="button"
          className="q-upd-tx q-upd-notes"
          onClick={() => {
            dismissHarnessActivity();
            onOpen();
          }}
        >
          <span className="q-upd-ic" style={{ marginRight: 6 }}>
            {pill.tone === "running" ? (
              <BusyIcon />
            ) : pill.tone === "done" ? (
              <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            ) : (
              <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
          </span>
          {text}
        </button>
      </Tip>
    </div>
  );
}
