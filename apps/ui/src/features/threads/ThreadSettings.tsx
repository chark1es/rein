import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { HeldGroup, SwitchSkeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { DefaultModelSettings } from "@/features/models/DefaultModelSettings";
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
  lifecycleResource,
  SUBAGENT_LIMIT_DEFAULT,
  SUBAGENT_LIMIT_MAX,
  wholeWithin,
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
import { formatList } from "@/lib/i18n";
import { isImeKey } from "@/lib/softwareKeyboard";
import { clientFor, getState, patchMachine, useApp } from "@/lib/store/appStore";
import { MODE_CHOICES } from "@/lib/threadControls";
import { setThreadGroupsOn } from "./groups";

/**
 * Settings → Threads → New threads covers the model and permission mode a new thread starts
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
      <DefaultModelSettings />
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

/** A whole-number field. It saves on Enter or when it loses focus, as T3's day count does. */
function CountField({
  value,
  min,
  max,
  mixed,
  disabled,
  label,
  unit,
  onCommit,
}: {
  value: number;
  min: number;
  max: number;
  /** The computers in scope keep different counts: the field starts empty. */
  mixed: boolean;
  disabled: boolean;
  label: string;
  /** The word after the field, for the count typed so far. */
  unit?: (count: number) => string;
  onCommit: (count: number) => void;
}) {
  const shown = mixed ? "" : String(value);
  const [text, setText] = useState(shown);
  useEffect(() => setText(shown), [shown]);
  const commit = () => {
    const next = wholeWithin(Number(text), min, max);
    if (text === "" || next === null) {
      setText(shown);
      return;
    }
    if (mixed || next !== value) onCommit(next);
  };
  return (
    <>
      {mixed && text === "" ? <MixedLabel /> : null}
      <input
        className="q-input q-num q-input-num"
        type="number"
        inputMode="numeric"
        min={min}
        max={max}
        step={1}
        value={text}
        disabled={disabled}
        aria-label={label}
        onChange={(event) => setText(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !isImeKey(event)) {
            event.preventDefault();
            commit();
          }
        }}
      />
      {unit ? (
        <span className="q-faint" style={{ fontSize: 12 }}>
          {unit(wholeWithin(Number(text), min, max) ?? value)}
        </span>
      ) : null}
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
/** Keep awake: a daemon that can do it where it runs sends the value (ADR-262). */
const AWAKE_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  present: (value) => value.keep_awake !== undefined,
};
/** The subagent limit: a daemon that enforces it sends the value (ADR-273). */
const SUBAGENTS_FIELD: FieldSpec<ThreadLifecycleSettings> = {
  present: (value) => value.max_active_subagents !== undefined,
};

/**
 * Whether any computer in scope is new enough for the field. One whose
 * administrator locks it has it too, though it is never a write target.
 */
function hasField(field: ScopedSettings<ThreadLifecycleSettings>): boolean {
  return field.skipped.length < field.writable.length;
}

/**
 * Whether a group has nothing to draw: its read failed, which the auto-settle
 * group above says, with the retry. While the read runs the group stands with
 * its heading, its words and a skeleton for the switch, so nothing below it
 * moves when the answer comes (ADR-299).
 */
function unread(field: ScopedSettings<ThreadLifecycleSettings>): boolean {
  return field.value === null && !field.loading;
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
  if (!settings && error && !loading) {
    return (
      <div className="q-group">
        <h2>{t("threads.autoSettle.title")}</h2>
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
      </div>
    );
  }
  // Its own rows with a new computer's rules until the read answers.
  const held = settings === null;
  const days = held ? AUTO_SETTLE_DEFAULT_DAYS : (inactive.value?.auto_settle_after_days ?? null);
  const inactiveMixed = inactive.mixed((value) => value.auto_settle_after_days === null);
  const inactiveDisabled = inactive.saving || !inactive.canEdit;
  // Keeping threads with a pull request matters wherever inactive ones settle,
  // also on a computer whose day count is locked.
  const settlesInactive =
    held ||
    settings.auto_settle_after_days !== null ||
    mixed((value) => value.auto_settle_after_days === null);
  return (
    <HeldGroup waiting={held} label={t("common:loading")}>
      <h2>{t("threads.autoSettle.title")}</h2>
      <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.autoSettle.inactive")}</div>
          <div className="s">{t("threads.autoSettle.inactiveHint")}</div>
        </div>
        {inactive.value || held ? (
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
            <CountField
              value={days ?? AUTO_SETTLE_DEFAULT_DAYS}
              min={AUTO_SETTLE_MIN_DAYS}
              max={AUTO_SETTLE_MAX_DAYS}
              label={t("threads.autoSettle.days")}
              unit={(count) => t("threads.autoSettle.daysUnit", { count })}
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
            {keep.value || held ? (
              <div className="ctl">
                <ScopedSwitch
                  checked={keep.value?.keep_pull_requests === true}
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
    </HeldGroup>
  );
}

/**
 * Settings → Threads → Restarts: T3 Code's "Continue threads after restarts"
 * (ADR-117), a machine setting the daemon keeps beside auto-settle. On by
 * default; a thread can opt out from its menu.
 */
export function RestartSettings() {
  const { t } = useTranslation(["settings", "common"]);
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
  if (unread(restart)) return null;
  const enabled = settings?.continue_after_restart !== false;
  return (
    <div className="q-group">
      <h2>{t("threads.restarts.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.restarts.continue")}</div>
          <div className="s">{t("threads.restarts.continueHint")}</div>
        </div>
        <div className="ctl">
          {settings ? (
            <ScopedSwitch
              checked={enabled}
              mixed={mixed((value) => value.continue_after_restart !== false)}
              label={t("threads.restarts.continue")}
              disabled={saving || !restart.canEdit}
              onChange={(next) => void restart.save({ continue_after_restart: next })}
            />
          ) : (
            <SwitchSkeleton label={t("common:loading")} />
          )}
        </div>
      </div>
      <OutdatedNote computers={restart.skipped} readOnly={restart.readOnly} />
    </div>
  );
}

/**
 * Settings → Threads → Sleep (ADR-262): the computer stays awake while its
 * agents work. The daemon holds the system's sleep lock, so the switch is per
 * computer; one that sends no value (an older rein, or one inside WSL) is
 * named and left out of the write.
 */
export function KeepAwakeSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const awake = useScopedSettings(lifecycleResource, AWAKE_FIELD);
  const { value: settings, saving, mixed, writable, targets, skipped } = awake;
  if (writable.length === 0) return null;
  const supported = targets.length > 0;
  if (supported && unread(awake)) return null;
  return (
    <div className="q-group">
      <h2>{t("threads.sleep.title")}</h2>
      {supported ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("threads.sleep.keepAwake")}</div>
            <div className="s">{t("threads.sleep.keepAwakeHint")}</div>
          </div>
          <div className="ctl">
            {settings ? (
              <ScopedSwitch
                checked={settings?.keep_awake === true}
                mixed={mixed((value) => value.keep_awake === true)}
                label={t("threads.sleep.keepAwake")}
                disabled={saving}
                onChange={(next) => void awake.save({ keep_awake: next })}
              />
            ) : (
              <SwitchSkeleton label={t("common:loading")} />
            )}
          </div>
        </div>
      ) : null}
      {skipped.length > 0 ? (
        <p className="q-field-note">
          {t("threads.sleep.unavailable", {
            computers: formatList(skipped.map((computer) => computer.name)),
          })}
        </p>
      ) : null}
    </div>
  );
}

/**
 * Settings → Threads → Subagents (ADR-273): how many subagents each thread may
 * have at work at once. The daemon refuses the start past it, so the limit is
 * per computer; one that sends no value predates it and is named instead.
 */
export function SubagentLimitSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const limited = useScopedSettings(lifecycleResource, SUBAGENTS_FIELD);
  const { value: settings, saving, mixed, writable, targets, skipped } = limited;
  if (writable.length === 0) return null;
  if (targets.length === 0) {
    return (
      <div className="q-group">
        <h2>{t("threads.subagents.title")}</h2>
        <p className="q-field-note">{t("threads.subagents.updateDaemon")}</p>
      </div>
    );
  }
  if (unread(limited)) return null;
  // 0 is no limit.
  const limit = settings?.max_active_subagents ?? 0;
  const switchMixed = mixed((value) => (value.max_active_subagents ?? 0) > 0);
  return (
    <div className="q-group">
      <h2>{t("threads.subagents.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.subagents.limit")}</div>
          <div className="s">{t("threads.subagents.limitHint")}</div>
        </div>
        <div className="ctl">
          {settings ? (
            <ScopedSwitch
              checked={limit > 0}
              mixed={switchMixed}
              label={t("threads.subagents.limit")}
              disabled={saving}
              onChange={(on) =>
                void limited.save({
                  max_active_subagents: on ? limit || SUBAGENT_LIMIT_DEFAULT : 0,
                })
              }
            />
          ) : (
            <SwitchSkeleton label={t("common:loading")} />
          )}
        </div>
      </div>
      {limit > 0 || switchMixed ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("threads.subagents.count")}</div>
            <div className="s">{t("threads.subagents.countHint", { max: SUBAGENT_LIMIT_MAX })}</div>
          </div>
          <div className="ctl">
            <CountField
              value={limit || SUBAGENT_LIMIT_DEFAULT}
              min={1}
              max={SUBAGENT_LIMIT_MAX}
              mixed={mixed((value) => value.max_active_subagents)}
              disabled={saving}
              label={t("threads.subagents.count")}
              onCommit={(next) => void limited.save({ max_active_subagents: next })}
            />
          </div>
        </div>
      ) : null}
      <OutdatedNote computers={skipped} />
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
  const { t } = useTranslation(["settings", "common"]);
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
  if (unread(suggest)) return null;
  const enabled = settings?.suggest_next_prompt === true;
  return (
    <div className="q-group">
      <h2>{t("threads.suggestions.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.suggestions.suggest")}</div>
          <div className="s">{t("threads.suggestions.suggestHint")}</div>
        </div>
        <div className="ctl">
          {settings ? (
            <ScopedSwitch
              checked={enabled}
              mixed={mixed((value) => value.suggest_next_prompt === true)}
              label={t("threads.suggestions.suggest")}
              disabled={saving || !suggest.canEdit}
              onChange={(next) => void suggest.save({ suggest_next_prompt: next })}
            />
          ) : (
            <SwitchSkeleton label={t("common:loading")} />
          )}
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
