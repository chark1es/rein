import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  AUTO_SETTLE_DEFAULT_DAYS,
  AUTO_SETTLE_MAX_DAYS,
  AUTO_SETTLE_MIN_DAYS,
  clampAutoSettleDays,
  loadLifecycleSettings,
  saveLifecycleSettings,
  useLifecycleSettings,
} from "@/features/threads/lifecycleSettings";
import {
  setConfirmUnpin,
  setDefaultPermissionMode,
  setGroupByProject,
  setWorkingSection,
  useThreadSettings,
} from "@/features/threads/settings";
import type { RuntimeMode } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { errorWords } from "@/lib/client/errors";
import {
  clientFor,
  getState,
  patchMachine,
  restartContinueSupported,
  threadLifecycleSupported,
  threadPullRequestSettleSupported,
  useApp,
} from "@/lib/store/appStore";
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

/** Whether the connected daemon stores ADR-056 placement and its settings. */
function useLifecycleDaemon(): boolean {
  return useApp((state) => threadLifecycleSupported(state));
}

/** The 1–90 day field. It saves on Enter or when it loses focus, as T3's does. */
function AutoSettleDays({
  days,
  disabled,
  onCommit,
}: {
  days: number;
  disabled: boolean;
  onCommit: (days: number) => void;
}) {
  const { t } = useTranslation("settings");
  const [text, setText] = useState(String(days));
  useEffect(() => setText(String(days)), [days]);
  const commit = () => {
    const next = clampAutoSettleDays(Number(text));
    if (next === null) {
      setText(String(days));
      return;
    }
    if (next !== days) onCommit(next);
  };
  return (
    <>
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

/**
 * Settings → Threads → Auto-settle: the daemon's machine-wide rules. They
 * run on the daemon every minute, so they apply while the apps are closed.
 */
export function AutoSettleSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const lifecycle = useLifecycleDaemon();
  const settlesFromPullRequests = useApp((state) => threadPullRequestSettleSupported(state));
  const connection = useApp((state) => state.connection.status);
  const { settings, loading, saving, error } = useLifecycleSettings();

  useEffect(() => {
    if (lifecycle && connection === "online") void loadLifecycleSettings();
  }, [lifecycle, connection]);

  if (!lifecycle) {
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
              onClick={() => void loadLifecycleSettings()}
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
  const days = settings.auto_settle_after_days;
  return (
    <div className="q-group">
      <h2>{t("threads.autoSettle.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.autoSettle.inactive")}</div>
          <div className="s">{t("threads.autoSettle.inactiveHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={days !== null}
            aria-label={t("threads.autoSettle.inactive")}
            disabled={saving}
            onCheckedChange={() =>
              void saveLifecycleSettings({
                auto_settle_after_days: days === null ? AUTO_SETTLE_DEFAULT_DAYS : null,
              })
            }
          />
        </div>
      </div>
      {days !== null ? (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("threads.autoSettle.days")}</div>
              <div className="s">{t("threads.autoSettle.daysHint")}</div>
            </div>
            <div className="ctl">
              <AutoSettleDays
                days={days}
                disabled={saving}
                onCommit={(next) => void saveLifecycleSettings({ auto_settle_after_days: next })}
              />
            </div>
          </div>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("threads.autoSettle.keepPullRequests")}</div>
              <div className="s">{t("threads.autoSettle.keepPullRequestsHint")}</div>
            </div>
            <div className="ctl">
              <Switch
                checked={settings.keep_pull_requests}
                aria-label={t("threads.autoSettle.keepPullRequests")}
                disabled={saving}
                onCheckedChange={() =>
                  void saveLifecycleSettings({ keep_pull_requests: !settings.keep_pull_requests })
                }
              />
            </div>
          </div>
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
          <Switch
            checked={settlesFromPullRequests && settings.settle_on_merge}
            aria-label={t("threads.autoSettle.merged")}
            disabled={!settlesFromPullRequests || saving}
            onCheckedChange={() =>
              void saveLifecycleSettings({ settle_on_merge: !settings.settle_on_merge })
            }
          />
        </div>
      </div>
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
  const supported = useApp((state) => restartContinueSupported(state));
  const connection = useApp((state) => state.connection.status);
  const { settings, saving } = useLifecycleSettings();

  useEffect(() => {
    if (supported && connection === "online" && !settings) void loadLifecycleSettings();
  }, [supported, connection, settings]);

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
          <Switch
            checked={enabled}
            aria-label={t("threads.restarts.continue")}
            disabled={saving}
            onCheckedChange={() => void saveLifecycleSettings({ continue_after_restart: !enabled })}
          />
        </div>
      </div>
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
  const supported = useApp((state) => threadLifecycleSupported(state));
  const { settings, saving } = useLifecycleSettings();
  // The auto-settle group above loads the settings both groups share and
  // shows their loading and error states.
  if (!supported || !settings) return null;
  if (settings.suggest_next_prompt === undefined) {
    return (
      <div className="q-group">
        <h2>{t("threads.suggestions.title")}</h2>
        <p className="q-field-note">{t("threads.suggestions.updateDaemon")}</p>
      </div>
    );
  }
  const enabled = settings.suggest_next_prompt;
  return (
    <div className="q-group">
      <h2>{t("threads.suggestions.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.suggestions.suggest")}</div>
          <div className="s">{t("threads.suggestions.suggestHint")}</div>
        </div>
        <div className="ctl">
          <Switch
            checked={enabled}
            aria-label={t("threads.suggestions.suggest")}
            disabled={saving}
            onCheckedChange={() => void saveLifecycleSettings({ suggest_next_prompt: !enabled })}
          />
        </div>
      </div>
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
            disabled={older || saving}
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
    <div className="q-group">
      <h2>{t("labs.sidebar")}</h2>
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
    <div className="q-group">
      <h2>{t("labs.threadMovesHeading")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("labs.threadMoves")}</div>
          <div className="s">{t("labs.threadMovesHint", { computer })}</div>
        </div>
        <div className="ctl">
          <Switch
            aria-label={t("labs.threadMoves")}
            checked={enabled === true}
            disabled={enabled == null || saving}
            onCheckedChange={() => void save(!enabled)}
          />
        </div>
      </div>
      {enabled === null ? (
        <p className="q-field-note">{t("labs.threadMovesOlder", { computer })}</p>
      ) : null}
      {failed ? (
        <p role="alert" className="q-field-note">
          {t("errors.didNotStick")}
        </p>
      ) : null}
    </div>
  );
}
