import { ChevronDownIcon, ClockIcon } from "lucide-react";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";

import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { HeldButton } from "@/components/ui/tips";
import type { FailoverOptions, HarnessKind } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { usePress } from "@/hooks/use-press";
import { harnessLabel } from "@/lib/entities";
import { absoluteTime } from "@/lib/format";
import { useApp } from "@/lib/store/appStore";

import { countdownPrecise } from "./presentation";
import {
  cancelResume,
  failOver,
  getUsageState,
  loadFailoverOptions,
  loadResets,
  resumeNow,
  useUsage,
} from "./usageStore";

/**
 * The auto-resume card. It renders a countdown and two typed actions; the
 * daemon decides whether a resume is still possible.
 */
export function AutoResumeCards({
  compact = false,
  threadId,
}: {
  compact?: boolean;
  /** When set, only this thread's schedule is rendered. */
  threadId?: string;
}) {
  const resets = useUsage((state) => state.resets);
  const pending = useUsage((state) => state.pending);
  const failover = useUsage((state) => state.failover);
  const actionError = useUsage((state) => state.actionError);
  const threads = useApp((state) => state.threads);
  const thread = threadId ? threads[threadId] : undefined;
  const { t } = useTranslation("usage");
  const press = usePress();

  // A thread can open without ever visiting Usage, so the schedule list is
  // fetched lazily as soon as the summary says one is armed.
  useEffect(() => {
    if (!threadId) return;
    if (getUsageState().resets || !thread?.resume_at) return;
    void loadResets();
  }, [threadId, thread?.resume_at]);

  const schedules = (resets?.schedules ?? []).filter(
    (schedule) =>
      (schedule.state === "scheduled" || schedule.state === "waiting") &&
      (threadId === undefined || schedule.thread_id === threadId),
  );
  // The countdown ticks only while there is a card to count down on.
  const now = useNow(schedules.length > 0 ? 1_000 : null);
  // Ask the daemon where each paused thread could go as soon as its card
  // shows, so the action can say up front when there is nowhere.
  const pausedIds = schedules.map((schedule) => schedule.thread_id).join(",");
  useEffect(() => {
    for (const id of pausedIds.split(",").filter(Boolean)) {
      if (!getUsageState().failover[id]) void loadFailoverOptions(id);
    }
  }, [pausedIds]);

  if (schedules.length === 0) return null;

  return (
    <>
      {schedules.map((schedule) => {
        const thread = threads[schedule.thread_id];
        const state = pending[schedule.thread_id];
        const harness = thread?.harness;
        return (
          // One slim strip above the composer, as T3 Code shows it: what
          // happened and when the turn resumes, then three small actions.
          // The thread is already on screen, so its title is not repeated.
          <div key={schedule.schedule_id} className="q-resume-bar" role="status" aria-live="polite">
            <ClockIcon className="q-icon s14 q-resume-ic" strokeWidth={1.75} aria-hidden />
            <div className="q-resume-text">
              <span className="q-resume-ttl">{t("resume.limitReached")}</span>{" "}
              <span className="num q-resume-when">
                {t("resume.resumesAt", {
                  time: absoluteTime(schedule.resume_at),
                  countdown: countdownPrecise(schedule.resume_at, now),
                })}
              </span>
              {schedule.last_error ? (
                <span className="q-danger q-resume-err">
                  {t("resume.lastFailed", { error: schedule.last_error })}
                </span>
              ) : null}
            </div>
            <div className="q-resume-acts">
              <FailOverMenu
                compact={compact}
                options={failover[schedule.thread_id]}
                harness={harness}
                busy={state !== undefined}
                label={state === "failover" ? t("resume.failingOver") : t("resume.failOver")}
                onChoose={(choice) => void failOver(schedule.thread_id, choice)}
              />
              <button
                type="button"
                className="q-resume-act"
                disabled={state !== undefined}
                onClick={() => void cancelResume(schedule.thread_id)}
              >
                <SwapLabel
                  labels={[t("resume.cancel"), t("resume.cancelling")]}
                  on={state === "cancel"}
                />
              </button>
              <button
                type="button"
                className="q-resume-act primary"
                disabled={state !== undefined}
                // The request names the thread only: whatever waits there resumes.
                {...press.button(
                  JSON.stringify([
                    [schedule.thread_id, schedule.schedule_id, schedule.resume_at],
                    [schedule.prompt, schedule.mode_ceiling, schedule.failover],
                  ]),
                  { onClick: () => void resumeNow(schedule.thread_id) },
                )}
              >
                <SwapLabel
                  labels={[t("resume.resumeNow"), t("resume.resuming")]}
                  on={state === "resume"}
                />
              </button>
            </div>
          </div>
        );
      })}
      {actionError ? (
        <p className="q-danger" style={{ fontSize: 12, margin: "-4px 0 8px" }}>
          {actionError.message}
          {actionError.hint ? ` ${actionError.hint}` : ""}
        </p>
      ) : null}
    </>
  );
}

/**
 * "Fail over…": resume now on another model or account. The daemon picks the
 * default and lists the rest; this only shows them and sends the choice back.
 */
function FailOverMenu({
  options,
  harness,
  busy,
  label,
  compact,
  onChoose,
}: {
  options: FailoverOptions | undefined;
  harness: HarnessKind | undefined;
  busy: boolean;
  label: string;
  compact: boolean;
  onChoose: (choice: { model: string; account: string | null }) => void;
}) {
  const { t } = useTranslation("usage");
  const none = options !== undefined && options.options.length === 0;
  // The daemon's own reason is shown as sent; ours covers a reply without one.
  const reason = none ? (options.unavailable ?? t("resume.noFailover")) : null;
  // One reason shared by every row reads once, as the heading.
  const reasons = new Set(options?.options.map((choice) => choice.reason));
  const perRow = reasons.size > 1;
  if (reason !== null) {
    return (
      <HeldButton className="q-resume-act" reason={reason}>
        {label}
        <ChevronDownIcon className="q-icon s12" strokeWidth={1.75} aria-hidden />
      </HeldButton>
    );
  }
  return (
    <Menu>
      <MenuTrigger className="q-resume-act" disabled={busy || options === undefined}>
        {label}
        <ChevronDownIcon className="q-icon s12" strokeWidth={1.75} aria-hidden />
      </MenuTrigger>
      <MenuContent align={compact ? "center" : "end"} className="w-72 max-w-90">
        <MenuGroup>
          <MenuGroupLabel>
            {harness
              ? t("resume.resumeOn", { harness: harnessLabel(harness) })
              : t("resume.resumeOnUnknown")}
          </MenuGroupLabel>
          {options?.options.map((choice, index) => (
            <MenuItem
              key={`${choice.model}:${choice.account ?? ""}`}
              label={choice.model}
              description={perRow ? choice.reason : undefined}
              onSelect={() => onChoose({ model: choice.model, account: choice.account })}
            >
              <span className="font-mono">{choice.model}</span>
              {choice.account_label ? (
                <span className="text-muted-foreground"> · {choice.account_label}</span>
              ) : null}
              {index === 0 ? (
                <span className="text-muted-foreground"> · {t("resume.default")}</span>
              ) : null}
            </MenuItem>
          ))}
        </MenuGroup>
      </MenuContent>
    </Menu>
  );
}
