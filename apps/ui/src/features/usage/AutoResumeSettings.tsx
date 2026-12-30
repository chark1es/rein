import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel, SwapText } from "@/components/common/SwapLabel";
import { HeldGroup, LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  type FieldSpec,
  type ScopedSettings,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import type { AccountLimitsInterval, AutoResumePolicy } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { formatDuration } from "@/lib/i18n/durations";
import { setGroupLimitsByProvider, useGroupLimitsByProvider } from "./limitDisplay";
import {
  accountLimitsSettingsResource,
  autoResumePolicyResource,
  type ScopedAccountLimitsSettings,
  type ScopedAutoResumePolicy,
} from "./usageStore";

const WAIT_CHOICES: Array<{ amount: number; unit: "minute" | "hour"; ms: number }> = [
  { amount: 30, unit: "minute", ms: 30 * 60_000 },
  { amount: 2, unit: "hour", ms: 2 * 60 * 60_000 },
  { amount: 6, unit: "hour", ms: 6 * 60 * 60_000 },
  { amount: 24, unit: "hour", ms: 24 * 60 * 60_000 },
];

function Toggle({
  checked,
  label,
  onChange,
}: {
  checked: boolean;
  label: string;
  onChange: (next: boolean) => void;
}) {
  return <Switch checked={checked} aria-label={label} onCheckedChange={() => onChange(!checked)} />;
}

const INTERVALS: AccountLimitsInterval[] = ["off", "one_minute", "five_minutes", "fifteen_minutes"];

/**
 * How often the daemon reads every account in the background. It saves on
 * pick, apart from the policy's draft. A connection without admin scope
 * (the daemon says so with the setting) sees it disabled; against an older
 * daemon that does not say, a refused change goes back to the daemon's value
 * and says why.
 */
function AccountLimitsCheck() {
  const { t } = useTranslation(["settings", "common"]);
  // Per computer: one older than account limits has no interval to set, and
  // one that refuses this device's changes keeps its own; both are named.
  const scoped = useScopedSettings(accountLimitsSettingsResource, ACCOUNT_LIMITS_FIELD);
  const { value: settings, saving, mixed, save } = scoped;
  if (scoped.writable.length === 0) return null;
  if (scoped.targets.length === 0 && scoped.readOnly.length === 0) return null;
  const editable = scoped.canEdit;
  const intervalMixed = mixed((value) => value.refresh_interval);

  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("resume.checkLimits")}</div>
          <div className="s">
            {editable ? t("resume.checkLimitsHint") : t("resume.checkLimitsAdminOnly")}
          </div>
        </div>
        <div className="ctl">
          {settings ? (
            <>
              {intervalMixed ? <MixedLabel /> : null}
              <ChipSelect<AccountLimitsInterval>
                label={t("resume.checkLimits")}
                value={settings.refresh_interval}
                disabled={saving || !editable}
                options={INTERVALS.map((interval) => ({
                  value: interval,
                  label: t(`resume.interval.${interval}`),
                }))}
                onChange={(next) => {
                  if (intervalMixed || next !== settings.refresh_interval) {
                    void save({ refresh_interval: next });
                  }
                }}
              />
            </>
          ) : (
            <LoadingState label={t("common:loading")}>
              <Skeleton className="h-8 w-36 rounded-md" />
            </LoadingState>
          )}
        </div>
      </div>
      <OutdatedNote
        computers={[...scoped.outdated, ...scoped.skipped]}
        unreadable={scoped.unreadable}
        readOnly={editable ? scoped.readOnly : []}
      />
      {scoped.error ? (
        <p className="q-danger text-xs mt-2">{errorWords(scoped.error).message}</p>
      ) : null}
    </>
  );
}

function AccountLimitsPreferences() {
  const { t } = useTranslation("settings");
  const grouped = useGroupLimitsByProvider();
  return (
    <div className="q-group">
      <h2>{t("resume.accountLimits")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("resume.groupLimits")}</div>
          <div className="s">{t("resume.groupLimitsHint")}</div>
        </div>
        <div className="ctl">
          <Toggle
            checked={grouped}
            label={t("resume.groupLimits")}
            onChange={setGroupLimitsByProvider}
          />
        </div>
      </div>
      <AccountLimitsCheck />
    </div>
  );
}

/** The interval, on a daemon that has account limits and lets this device change it. */
const ACCOUNT_LIMITS_FIELD: FieldSpec<ScopedAccountLimitsSettings> = {
  present: (value) => !value.unsupported,
  editable: (value) => value.editable,
};

/**
 * Settings for the daemon's auto-resume policy. The form edits a draft and
 * sends the whole policy to every computer in the Settings scope (ADR-159);
 * each daemon is the only scheduler of its own threads.
 */
export function AutoResumeSettings() {
  const { t } = useTranslation("settings");
  const scoped = useScopedSettings(autoResumePolicyResource);
  // A new scope starts a new draft from the computers it names.
  return (
    <div className="q-form">
      <h1>{t("resume.title")}</h1>
      <PolicyForm
        key={scoped.writable.map((computer) => computer.key).join("\u0000")}
        scoped={scoped}
      />
      <AccountLimitsPreferences />
    </div>
  );
}

type PolicyField = keyof AutoResumePolicy;

/** What a new computer has, drawn until the ones in scope have answered. */
const NEW_POLICY: ScopedAutoResumePolicy = {
  failover: false,
  max_wait_ms: 6 * 60 * 60_000,
  // The daemon's own words, which are not translated: they fill the same lines.
  prompt:
    "The usage limit reset. Continue the work from where you stopped; do not repeat completed steps.",
  jitter_ms: 5_000,
  observed: 0,
};

function PolicyForm({ scoped }: { scoped: ScopedSettings<ScopedAutoResumePolicy> }) {
  const { t } = useTranslation(["settings", "common"]);
  const { value: stored, saving, error, mixed } = scoped;
  // Only the fields edited here: every other field shows the latest policy,
  // so a change made on another device since shows as soon as it is read.
  const [edits, setEdits] = useState<Partial<AutoResumePolicy>>({});

  if (!stored && error) {
    return <p className="q-danger text-xs mt-2">{errorWords(error).message}</p>;
  }
  const held = stored === null;
  const policy = stored ?? NEW_POLICY;

  const draft: ScopedAutoResumePolicy = { ...policy, ...edits };
  const edited = Object.keys(edits) as PolicyField[];
  const patch = (next: Partial<AutoResumePolicy>) =>
    setEdits((current) => ({ ...current, ...next }));
  // Only the fields changed here are sent: each computer keeps its own value
  // of every other field, even one shown as Mixed (ADR-159). A save clears
  // the edits it stored (unless they were typed over meanwhile); a refused
  // one keeps them, so Save tries again and Reset drops them.
  const save = () => {
    const sent = { ...edits };
    void scoped.save(sent).then((stored) => {
      if (!stored) return;
      setEdits((current) => {
        const rest = { ...current };
        for (const field of Object.keys(sent) as PolicyField[]) {
          if (rest[field] === sent[field]) delete rest[field];
        }
        return rest;
      });
    });
  };
  // A field the computers disagree on, and the draft has not touched.
  const differs = (field: PolicyField) => mixed((value) => value[field]) && !(field in edits);

  return (
    <>
      <p className="lead">{t("resume.lead")}</p>

      <HeldGroup waiting={held} label={t("common:loading")}>
        <h2>{t("resume.policy")}</h2>
        <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("resume.automatically")}</div>
            <div className="s">
              <SwapText
                texts={[t("resume.sameModelHint"), t("resume.failoverHint")]}
                on={draft.failover}
              />
            </div>
          </div>
          <div className="ctl">
            {differs("failover") ? <MixedLabel /> : null}
            <span className="q-faint" style={{ fontSize: 12 }}>
              <SwapLabel
                labels={[t("resume.sameModel"), t("resume.failoverFirst")]}
                on={draft.failover}
              />
            </span>
            <Toggle
              checked={draft.failover}
              label={t("resume.failoverLabel")}
              onChange={(failover) => patch({ failover })}
            />
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("resume.longestWait")}</div>
            <div className="s">{t("resume.longestWaitHint")}</div>
          </div>
          <div className="ctl">
            {differs("max_wait_ms") ? <MixedLabel /> : null}
            <ChipSelect<string>
              label={t("resume.longestWait")}
              value={String(draft.max_wait_ms)}
              options={WAIT_CHOICES.map((choice) => ({
                value: String(choice.ms),
                label: formatNumber(choice.amount, {
                  style: "unit",
                  unit: choice.unit,
                  unitDisplay: "long",
                }),
              }))}
              onChange={(next) => patch({ max_wait_ms: Number(next) })}
            />
            {!WAIT_CHOICES.some((choice) => choice.ms === draft.max_wait_ms) ? (
              <span className="q-faint" style={{ fontSize: 12 }}>
                {t("resume.current", { duration: formatDuration(draft.max_wait_ms) })}
              </span>
            ) : null}
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("resume.jitter")}</div>
            <div className="s">{t("resume.jitterHint")}</div>
          </div>
          <div className="ctl">
            {differs("jitter_ms") ? <MixedLabel /> : null}
            <input
              className="q-input q-input-num"
              type="number"
              min={0}
              step={5}
              value={Math.round(draft.jitter_ms / 1000)}
              aria-label={t("resume.jitterLabel")}
              onChange={(event) =>
                patch({ jitter_ms: Math.max(0, Number(event.target.value) || 0) * 1000 })
              }
            />
            <span className="q-faint" style={{ fontSize: 12 }}>
              {t("resume.seconds")}
            </span>
          </div>
        </div>
        <div className="q-field" style={{ alignItems: "flex-start" }}>
          <div className="lab">
            <div className="t">{t("resume.prompt")}</div>
            <div className="s">{t("resume.promptHint")}</div>
          </div>
          <div className="ctl">
            {differs("prompt") ? <MixedLabel /> : null}
            {/* Never shorter than the daemon's own prompt, so another one that is
                read later, or typed, does not pull up what stands under it. */}
            <span className="q-input-room">
              <span className="q-input q-swap-i" data-text={NEW_POLICY.prompt} aria-hidden />
              <textarea
                value={draft.prompt}
                aria-label={t("resume.prompt")}
                rows={1}
                ref={(node) => {
                  // Grows with its text instead of showing a resize grip.
                  if (node) {
                    node.style.height = "auto";
                    node.style.height = `${node.scrollHeight}px`;
                  }
                }}
                onChange={(event) => patch({ prompt: event.target.value })}
                className="q-input"
              />
            </span>
          </div>
        </div>
        <div className="q-savebar">
          <span className="note">
            <SwapText
              texts={[t("resume.failoverOff"), t("resume.failoverOn")].map(
                (state) => `${t("resume.observed", { count: policy.observed })} · ${state}`,
              )}
              on={policy.failover}
            />
          </span>
          <button
            type="button"
            className="q-btn ghost"
            onClick={() => setEdits({})}
            disabled={saving || edited.length === 0}
          >
            {t("common:reset")}
          </button>
          <button
            type="button"
            className="q-btn primary"
            disabled={saving || edited.length === 0}
            onClick={save}
          >
            <SwapLabel labels={[t("resume.savePolicy"), t("common:saving")]} on={saving} />
          </button>
        </div>
      </HeldGroup>
    </>
  );
}
