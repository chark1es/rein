import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  type FieldSpec,
  type ScopedSettings,
  useScopedSettings,
} from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote, ScopedSwitch } from "@/features/settingsScope/ScopedControls";
import {
  AUTO_SETTLE_DEFAULT_DAYS,
  AUTO_SETTLE_MAX_DAYS,
  AUTO_SETTLE_MIN_DAYS,
  clampAutoSettleDays,
  lifecycleResource,
} from "@/features/threads/lifecycleSettings";
import {
  setConfirmUnpin,
  setDefaultPermissionMode,
  setGroupByProject,
  setWorkingSection,
  useThreadSettings,
} from "@/features/threads/settings";
import type { RuntimeMode, ThreadLifecycleSettings } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { errorWords } from "@/lib/client/errors";
import { clientFor, getState, patchMachine, useApp } from "@/lib/store/appStore";
import { MODE_CHOICES } from "@/lib/threadControls";
import { setThreadGroupsOn } from "./groups";

/**
 * Settings → Threads → New threads: the permission mode a new thread starts
 * on, and the mode a thread must differ from to show its settings next to the
 * model.
 *
 * The section renders inside the Threads page, which also owns the title
 * settings; it deliberately carries no page heading of its own.
 */
export function NewThreadDefaults() {
  const { t } = useTranslation(["settings", "common"]);
  const settings = useThreadSettings();
  return (
    <div className="q-group">
      <h2>{t("threads.newThreads")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.permissions")}</div>
          <div className="s">{t("threads.permissionsHint")}</div>
        </div>
        <div className="ctl">
          <SegmentedControl
            className="q-seg-stack"
            aria-label={t("threads.defaultPermissions")}
            value={settings.defaultPermissionMode}
            onValueChange={(value) => {
              if (value) setDefaultPermissionMode(value as RuntimeMode);
            }}
          >
            {MODE_CHOICES.map((choice) => (
              <SegmentedControlItem key={choice.value} value={choice.value}>
                {t(`common:permissionModes.${choice.value}`)}
              </SegmentedControlItem>
            ))}
          </SegmentedControl>
        </div>
      </div>
      <p className="q-field-note">{t("threads.planNote")}</p>
    </div>
  );
}

/** The 1–90 day field. It saves on Enter or when it loses focus, as T3's does. */
function AutoSettleDays({
  days,
  mixed,
  disabled,
  onCommit,
}: {
  days: number;
  /** The computers in scope keep different day counts: the field starts empty. */
  mixed: boolean;
  disabled: boolean;
  onCommit: (days: number) => void;
}) {
  const { t } = useTranslation("settings");
  const shown = mixed ? "" : String(days);
  const [text, setText] = useState(shown);
  useEffect(() => setText(shown), [shown]);
  const commit = () => {
    const next = clampAutoSettleDays(Number(text));
    if (text === "" || next === null) {
      setText(shown);
      return;
    }
    if (mixed || next !== days) onCommit(next);
  };
  return (
    <>
      {mixed && text === "" ? <MixedLabel /> : null}
      <input
        className="q-input q-num q-input-num"
        type="number"
        inputMode="numeric"
        min={AUTO_SETTLE_MIN_DAYS}
        max={AUTO_SETTLE_MAX_DAYS}
        step={1}
        value={text}
        disabled={disabled}
        aria-label={t("threads.autoSettle.days")}
        onChange={(event) => setText(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            commit();
          }
        }}
      />
      <span className="q-faint" style={{ fontSize: 12 }}>
        {t("threads.autoSettle.daysUnit", { count: clampAutoSettleDays(Number(text)) ?? days })}
      </span>
    </>
  );
}

const INACTIVE_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  policyKey: "threads.autoSettleAfterDays",
};
const KEEP_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  policyKey: "threads.keepPullRequests",
};
/** Settling on a merge: a daemon from ADR-056's fourth lifecycle version on. */
const MERGE_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  policyKey: "threads.settleOnMerge",
  supports: (slice) => slice.threadLifecycle >= 4,
};
/** Continuing after restarts: a daemon whose hello says how it is set (ADR-117). */
const RESTART_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  policyKey: "threads.continueAfterRestart",
  supports: (slice) => slice.continueAfterRestart !== null,
};
/** Suggest next prompt: a daemon that sends the value at all (ADR-143). */
const SUGGEST_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  policyKey: "threads.suggestNextPrompt",
  present: (value) => value.suggest_next_prompt !== undefined,
};

/**
 * Whether any computer in scope is new enough for the field. One whose
 * administrator locks it has it too, though it is never a write target.
 */
function hasField(field: ScopedSettings<ThreadLifecycleSettings>): boolean {
  return field.skipped.length < field.writable.length;
}

/** Who locks a setting on the computer in front, or `null` when it can be changed. */
function useFrontManagedBy(policyKey: string): string | null {
  return useApp((state) =>
    state.managedPolicy?.locked_settings.includes(policyKey)
      ? state.managedPolicy.organization
      : null,
  );
}

/**
 * Settings → Threads → Auto-settle: the daemon's machine-wide rules. They
 * run on the daemon every minute, so they apply while the apps are closed.
 * Settings edits them on the computers in its scope (ADR-159).
 */
export function AutoSettleSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const scoped = useScopedSettings(lifecycleResource);
  // An administrator locks each rule on its own, so each has its own targets.
  const inactive = useScopedSettings(lifecycleResource, INACTIVE_FIELD);
  const keep = useScopedSettings(lifecycleResource, KEEP_FIELD);
  // Settling on a merge needs a newer daemon: the switch shows, mixes and
  // writes only the computers that have it, and names the others (ADR-159).
  const merge = useScopedSettings(lifecycleResource, MERGE_FIELD);
  const settlesFromPullRequests = hasField(merge);
  const { value: settings, loading, error, mixed } = scoped;

  if (scoped.writable.length === 0) {
    // Every computer in scope is older than ADR-056 (an unreachable one shows
    // the scope's own notice instead).
    if (scoped.outdated.length === 0) return null;
    return (
      <div className="q-group">
        <h2>{t("threads.autoSettle.title")}</h2>
        <p className="q-field-note">{t("threads.autoSettle.updateDaemon")}</p>
      </div>
    );
  }
  if (!settings) {
    return (
      <div className="q-group">
        <h2>{t("threads.autoSettle.title")}</h2>
        {error && !loading ? (
          <div className="q-empty">
            <p className="m-0">{errorWords(error).message}</p>
            <button
              type="button"
              className="q-btn secondary"
              style={{ marginTop: 12 }}
              onClick={scoped.reload}
            >
              {t("common:tryAgain")}
            </button>
          </div>
        ) : (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={3} control="switch" />
          </LoadingState>
        )}
      </div>
    );
  }
  const days = inactive.value?.auto_settle_after_days ?? null;
  const inactiveMixed = inactive.mixed((value) => value.auto_settle_after_days === null);
  const inactiveDisabled = inactive.saving || !inactive.canEdit;
  // Keeping threads with a pull request matters wherever inactive ones settle,
  // also on a computer whose day count is locked.
  const settlesInactive =
    settings.auto_settle_after_days !== null ||
    mixed((value) => value.auto_settle_after_days === null);
  return (
    <div className="q-group">
      <h2>{t("threads.autoSettle.title")}</h2>
      <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.autoSettle.inactive")}</div>
          <div className="s">{t("threads.autoSettle.inactiveHint")}</div>
        </div>
        {inactive.value ? (
          <div className="ctl">
            <ScopedSwitch
              checked={days !== null}
              mixed={inactiveMixed}
              label={t("threads.autoSettle.inactive")}
              disabled={inactiveDisabled}
              onChange={(on) =>
                void inactive.save({
                  auto_settle_after_days: on ? (days ?? AUTO_SETTLE_DEFAULT_DAYS) : null,
                })
              }
            />
          </div>
        ) : null}
      </div>
      {days !== null || inactiveMixed ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("threads.autoSettle.days")}</div>
            <div className="s">{t("threads.autoSettle.daysHint")}</div>
          </div>
          <div className="ctl">
            <AutoSettleDays
              days={days ?? AUTO_SETTLE_DEFAULT_DAYS}
              mixed={inactive.mixed((value) => value.auto_settle_after_days)}
              disabled={inactiveDisabled}
              onCommit={(next) => void inactive.save({ auto_settle_after_days: next })}
            />
          </div>
        </div>
      ) : null}
      <OutdatedNote computers={[]} readOnly={inactive.readOnly} />
      {settlesInactive ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("threads.autoSettle.keepPullRequests")}</div>
              <div className="s">{t("threads.autoSettle.keepPullRequestsHint")}</div>
            </div>
            {keep.value ? (
              <div className="ctl">
                <ScopedSwitch
                  checked={keep.value.keep_pull_requests}
                  mixed={keep.mixed((value) => value.keep_pull_requests)}
                  label={t("threads.autoSettle.keepPullRequests")}
                  disabled={keep.saving || !keep.canEdit}
                  onChange={(next) => void keep.save({ keep_pull_requests: next })}
                />
              </div>
            ) : null}
          </div>
          <OutdatedNote computers={[]} readOnly={keep.readOnly} />
        </>
      ) : null}
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.autoSettle.merged")}</div>
          <div className="s">
            {settlesFromPullRequests
              ? t("threads.autoSettle.mergedHint")
              : t("threads.autoSettle.mergedUpdateDaemon")}
          </div>
        </div>
        <div className="ctl">
          {/* An older daemon stores the choice but never acts on it, so there
              the switch stays off and cannot be changed rather than claiming
              to work. */}
          <ScopedSwitch
            checked={settlesFromPullRequests && merge.value?.settle_on_merge === true}
            mixed={settlesFromPullRequests && merge.mixed((value) => value.settle_on_merge)}
            label={t("threads.autoSettle.merged")}
            disabled={
              !settlesFromPullRequests || merge.value === null || merge.saving || !merge.canEdit
            }
            onChange={(next) => void merge.save({ settle_on_merge: next })}
          />
        </div>
      </div>
      {settlesFromPullRequests ? (
        <OutdatedNote computers={merge.skipped} readOnly={merge.readOnly} />
      ) : null}
      <p className="q-field-note">{t("threads.autoSettle.note")}</p>
    </div>
  );
}

/**
 * Settings → Threads → Restarts: T3 Code's "Continue threads after restarts"
 * (ADR-117), a machine setting the daemon keeps beside auto-settle. On by
 * default; a thread can opt out from its menu.
 */
export function RestartSettings() {
  const { t } = useTranslation("settings");
  const restart = useScopedSettings(lifecycleResource, RESTART_FIELD);
  const supported = hasField(restart);
  const { value: settings, saving, mixed } = restart;
  if (restart.writable.length === 0) return null;
  if (!supported) {
    return (
      <div className="q-group">
        <h2>{t("threads.restarts.title")}</h2>
        <p className="q-field-note">{t("threads.restarts.updateDaemon")}</p>
      </div>
    );
  }
  // The auto-settle group above shows the loading and error states for the
  // settings both groups share.
  if (!settings) return null;
  const enabled = settings.continue_after_restart !== false;
  return (
    <div className="q-group">
      <h2>{t("threads.restarts.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.restarts.continue")}</div>
          <div className="s">{t("threads.restarts.continueHint")}</div>
        </div>
        <div className="ctl">
          <ScopedSwitch
            checked={enabled}
            mixed={mixed((value) => value.continue_after_restart !== false)}
            label={t("threads.restarts.continue")}
            disabled={saving || !restart.canEdit}
            onChange={(next) => void restart.save({ continue_after_restart: next })}
          />
        </div>
      </div>
      <OutdatedNote computers={restart.skipped} readOnly={restart.readOnly} />
    </div>
  );
}

/**
 * Settings → Threads → Suggestions (ADR-143): the computer's **Suggest next
 * prompt**. The daemon asks the harness for the suggestion, so the switch is
 * per computer; a daemon that predates it sends no value and the group says to
 * update rein there.
 */
export function SuggestionSettings() {
  const { t } = useTranslation("settings");
  // A daemon that predates suggestions sends no value: it is named and left
  // out of the write. One still answering is written to, and shown once it has.
  const suggest = useScopedSettings(lifecycleResource, SUGGEST_FIELD);
  const { value: settings, saving, mixed, writable, skipped } = suggest;
  if (writable.length === 0) return null;
  if (!hasField(suggest)) {
    return (
      <div className="q-group">
        <h2>{t("threads.suggestions.title")}</h2>
        <p className="q-field-note">{t("threads.suggestions.updateDaemon")}</p>
      </div>
    );
  }
  // The auto-settle group above shows the loading and error states the groups share.
  if (!settings) return null;
  const enabled = settings.suggest_next_prompt === true;
  return (
    <div className="q-group">
      <h2>{t("threads.suggestions.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.suggestions.suggest")}</div>
          <div className="s">{t("threads.suggestions.suggestHint")}</div>
        </div>
        <div className="ctl">
          <ScopedSwitch
            checked={enabled}
            mixed={mixed((value) => value.suggest_next_prompt === true)}
            label={t("threads.suggestions.suggest")}
            disabled={saving || !suggest.canEdit}
            onChange={(next) => void suggest.save({ suggest_next_prompt: next })}
          />
        </div>
      </div>
      <OutdatedNote computers={skipped} readOnly={suggest.readOnly} />
    </div>
  );
}

/** Settings → Threads → Sidebar: this device's choices, as T3 keeps them per device. */
export function SidebarThreadSettings() {
  const { t } = useTranslation("settings");
  const settings = useThreadSettings();
  return (
    <div className="q-group">
      <h2>{t("threads.sidebar.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.sidebar.working")}</div>
          <div className="s">{t("threads.sidebar.workingHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={settings.workingSection}
            aria-label={t("threads.sidebar.working")}
            onCheckedChange={() => setWorkingSection(!settings.workingSection)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.sidebar.confirmUnpin")}</div>
          <div className="s">{t("threads.sidebar.confirmUnpinHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={settings.confirmUnpin}
            aria-label={t("threads.sidebar.confirmUnpin")}
            onCheckedChange={() => setConfirmUnpin(!settings.confirmUnpin)}
          />
        </div>
      </div>
      <p className="q-field-note">{t("threads.sidebar.deviceNote")}</p>
    </div>
  );
}

/**
 * Settings → Labs → Thread groups (ADR-145): the computer in front's own
 * switch, off by default. Every device follows it, so it is read from the
 * daemon's hello and its broadcasts, never from this device, and a change
 * sends the switch alone (`set_thread_groups_enabled`).
 */
export function ThreadGroupsSetting() {
  const { t } = useTranslation("settings");
  const enabled = useApp((state) => state.threadGroups);
  const computer = useApp((state) =>
    state.focus ? machineName(state.focus, state.machines[state.focus]?.name) : "",
  );
  const managedBy = useFrontManagedBy("threads.groups");
  const [saving, setSaving] = useState(false);
  const older = enabled === null;
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.threadGroups")}</div>
          <div className="s">{t("labs.threadGroupsHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={enabled === true}
            aria-label={t("labs.threadGroups")}
            disabled={older || saving || managedBy !== null}
            onCheckedChange={async () => {
              // Only the switch is sent: every other lifecycle setting stays
              // as that computer stored it (ADR-145).
              setSaving(true);
              await setThreadGroupsOn(enabled !== true);
              setSaving(false);
            }}
          />
        </div>
      </div>
      <p className="q-field-note">
        {older
          ? t("labs.threadGroupsOlder", { computer })
          : t("labs.threadGroupsNote", { computer })}
      </p>
      {managedBy !== null ? (
        <p className="q-field-note">{t("managed.by", { organization: managedBy })}</p>
      ) : null}
    </>
  );
}

/**
 * Settings → Labs → Sidebar: T3's "boring sidebar" (Labs → Group by
 * project), per device and off by default.
 */
export function GroupByProjectSetting() {
  const { t } = useTranslation("settings");
  const settings = useThreadSettings();
  return (
    <div className="q-lab">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.groupByProject")}</div>
          <div className="s">{t("labs.groupByProjectHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={settings.groupByProject}
            aria-label={t("labs.groupByProject")}
            onCheckedChange={() => setGroupByProject(!settings.groupByProject)}
          />
        </div>
      </div>
      <p className="q-field-note">{t("labs.groupByProjectNote")}</p>
      <ThreadGroupsSetting />
    </div>
  );
}

/** This computer opts in separately as a sender and receiver (ADR-176). */
export function ThreadMovesSetting() {
  const { t } = useTranslation("settings");
  const enabled = useApp((state) => state.threadMoves);
  const computer = useApp((state) =>
    state.focus ? machineName(state.focus, state.machines[state.focus]?.name) : "",
  );
  const managedBy = useFrontManagedBy("threads.moves");
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  async function save(next: boolean) {
    const key = getState().focus;
    setSaving(true);
    setFailed(false);
    try {
      const response = await clientFor(key)?.request({
        type: "set_thread_moves_enabled",
        enabled: next,
      });
      if (response?.type !== "thread_lifecycle_settings") {
        setFailed(true);
        return;
      }
      patchMachine(key, () => ({ threadMoves: response.settings.thread_moves ?? next }));
    } catch {
      setFailed(true);
    } finally {
      setSaving(false);
    }
  }
  return (
    <div className="q-lab">
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.threadMoves")}</div>
          <div className="s">{t("labs.threadMovesHint", { computer })}</div>
        </div>
        <div className="ctl">
          <Switch
            aria-label={t("labs.threadMoves")}
            checked={enabled === true}
            disabled={enabled == null || saving || managedBy !== null}
            onCheckedChange={() => void save(!enabled)}
          />
        </div>
      </div>
      {enabled === null ? (
        <p className="q-field-note">{t("labs.threadMovesOlder", { computer })}</p>
      ) : null}
      {managedBy !== null ? (
        <p className="q-field-note">{t("managed.by", { organization: managedBy })}</p>
      ) : null}
      {failed ? (
        <p role="alert" className="q-field-note">
          {t("errors.didNotStick")}
        </p>
      ) : null}
    </div>
  );
}
