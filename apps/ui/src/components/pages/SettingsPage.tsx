import "@/styles/pages.css";
import "@/styles/viewParts.css";
import "@/styles/settings.css";
import { CheckIcon, CopyIcon } from "lucide-react";
import type * as React from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect, ChipSelectAlign } from "@/components/common/ChipSelect";
import { PhoneSettingsIndex } from "@/components/pages/PhoneSettingsIndex";
import { preloadPanes } from "@/components/shell/lazyPanes";
import { PhoneSettingsBack } from "@/components/shell/PhoneNav";
import { ShortcutCaps } from "@/components/ui/kbd";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton, SwitchSkeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import { AccessSettings } from "@/features/access/AccessSettings";
import { AppearancePreview } from "@/features/appearance/AppearancePreview";
import {
  CustomCssSection,
  CustomThemeEditor,
  MachineColorsSection,
  ThemePicker,
} from "@/features/appearance/AppearanceSettings";
import { AutoMachineSettings } from "@/features/autoMachine/AutoMachineSettings";
import { CaptureSettings } from "@/features/capture/CaptureSettings";
import { ForgeSettings } from "@/features/forge/ForgeSettings";
import { GuestSettingsForm } from "@/features/guest/GuestSettings";
import { HarnessSettings } from "@/features/harnesses/HarnessSettings";
import { HomeWidgetsSettings } from "@/features/homeWidgets/HomeWidgetsSettings";
import { FleetVersions } from "@/features/hostUpdates/FleetVersions";
import { InstructionsSettings } from "@/features/instructions/InstructionsSettings";
import { MemorySettingsForm } from "@/features/memory/MemorySettings";
import {
  agentAlertsAvailabilityText,
  agentAlertsSwitchEnabled,
  loadAgentAlertSettings,
  setAgentAlertsEnabled,
  useAgentAlerts,
} from "@/features/notifications/agentAlerts";
import {
  type NotificationPermissionState,
  notificationChannel,
  useBrowserNotificationsUnavailable,
} from "@/features/notifications/channel";
import {
  type DeviceAlertsState,
  deviceFinishedAlertsEnabled,
  deviceLiveUpdatesEnabled,
  deviceLiveUpdatesSupported,
  deviceLiveUpdatesUsable,
  disableDeviceAlerts,
  enableDeviceAlerts,
  readDeviceAlerts,
  setDeviceFinishedAlerts,
  setDeviceLiveUpdates,
} from "@/features/notifications/devicePush";
import {
  deviceAvailabilityNote,
  deviceStatusLine,
  deviceToggleUsable,
} from "@/features/notifications/devicePushLabels";
import {
  type GlanceSupport,
  glanceLiveActivityEnabled,
  glanceSupport,
  setGlanceLiveActivity,
} from "@/features/notifications/glance";
import {
  displayedNotificationSetting,
  hostOfflineVisibility,
  type NotificationSettingKey,
  setNotificationSetting,
  useNotificationSettings,
} from "@/features/notifications/settings";
import { ProjectConfigSettings } from "@/features/projectConfig/ProjectConfigSettings";
import { ProxySettings } from "@/features/proxy/ProxySettings";
import { useRemote } from "@/features/remote/remoteStore";
import { LiveAccountForm, LiveHostsForm } from "@/features/remote/SettingsRemote";
import { SchedulesSettings } from "@/features/schedules/SchedulesSettings";
import { SecretsSettings } from "@/features/secrets/SecretsSettings";
import { ScopedPage } from "@/features/settingsScope/ScopedPage";
import { SettingsScopeBar } from "@/features/settingsScope/SettingsScopeBar";
import { beginSettingsVisit } from "@/features/settingsScope/scope";
import { SourceControlSettings } from "@/features/source-control/SourceControlSettings";
import { SyncSettings } from "@/features/sync/SyncSettings";
import { PromptModelSettings } from "@/features/text-generation/PromptModelSettings";
import { ThreadSettings } from "@/features/text-generation/TextGenerationSettings";
import { ArchivedThreads } from "@/features/threads/ArchivedThreads";
import { HistorySpaceSettings } from "@/features/threads/HistorySpaceSettings";
import { SnoozeOptionsSettings } from "@/features/threads/SnoozeOptionsSettings";
import { ThreadRowSettings } from "@/features/threads/ThreadRowSettings";
import {
  AutoSettleSettings,
  KeepAwakeSettings,
  NewThreadDefaults,
  RestartSettings,
  SidebarThreadSettings,
  SubagentLimitSettings,
  SuggestionSettings,
} from "@/features/threads/ThreadSettings";
import { AboutSettings } from "@/features/updates/AboutSettings";
import { useAppUpdate } from "@/features/updates/appUpdateStore";
import { AutoResumeSettings } from "@/features/usage/AutoResumeSettings";
import { VoiceSettings } from "@/features/voice/VoiceSettings";
import { WELCOME_ROUTE } from "@/features/welcome/welcome";
import { WorktreeSettings } from "@/features/worktrees/WorktreeSettings";
import { useIsPhone } from "@/hooks/use-media-query";
import {
  setFollowUpBehavior,
  setMultilineEnter,
  useFollowUpBehavior,
  useMultilineEnter,
} from "@/lib/chatSettings";
import {
  i18n,
  LOCALE_NAMES,
  LOCALES,
  type LocalePreference,
  setLocalePreference,
  systemLocale,
  useActiveLocale,
  useLocalePreference,
} from "@/lib/i18n";
import { commandGroupName, commandName, rebind } from "@/lib/keybindingLabels";
import {
  bindingAfterReset,
  bindingFor,
  COMMAND_GROUPS,
  COMMANDS,
  type CommandGroup,
  type CommandId,
  type CommandSpec,
  chordFromEvent,
  chordText,
  defaultTakenBy,
  formatChord,
  isApplePlatform,
  isCustomized,
  resetAllBindings,
  resetBinding,
  shortcutText,
  useKeybindingsVersion,
} from "@/lib/keybindings";
import { setMathRendering, useMathRendering } from "@/lib/math/detect";
import { desktopShellBridge, QUIT_BINDING, type ShellSettings } from "@/lib/platform/desktopShell";
import { deviceAlertsShell } from "@/lib/platform/push";
import { secretShell } from "@/lib/platform/secrets";
import { navigate, setTheme, setUi, type Theme, useApp } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";
import {
  setTerminalMatchesApp,
  setTerminalScreenReader,
  useTerminalMatchesApp,
  useTerminalScreenReader,
} from "@/lib/terminalTheme";
import {
  setToolCallMode,
  TOOL_CALL_MODES,
  type ToolCallMode,
  toolCallModeKey,
  useToolCallMode,
} from "@/lib/toolCallMode";

function Toggle({
  checked,
  label,
  onChange,
  disabled = false,
}: {
  checked: boolean;
  label: string;
  onChange?: (next: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <Switch
      checked={checked}
      aria-label={label}
      disabled={disabled}
      onCheckedChange={() => onChange?.(!checked)}
    />
  );
}

const SCHEMES: Theme[] = ["system", "light", "dark"];

function describeError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return i18n.t("settings:errors.didNotStick");
}

function GeneralForm() {
  const { t } = useTranslation(["settings", "common"]);
  const ownUpdate = useAppUpdate((view) => view.supported && view.update !== null);
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );
  const copyDataDir = () => {
    void navigator.clipboard?.writeText("~/.rein").then(() => {
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 1_500);
    });
  };
  return (
    <div className="q-form">
      <h1>{t("general.title")}</h1>
      <p className="lead">{t("general.lead")}</p>
      {/* The phone and the web update other machines too (ADR-095). */}
      <FleetVersions desktop={ownUpdate} />
      <StartupSettings />
      <AboutSettings>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("general.welcome")}</div>
            <div className="s">{t("general.welcomeHint")}</div>
          </div>
          <div className="ctl">
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => navigate(WELCOME_ROUTE)}
            >
              {t("general.welcomeOpen")}
            </button>
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("general.dataDirectory")}</div>
          </div>
          <div className="ctl">
            <Tip label={copied ? t("common:copied") : t("common:copy")}>
              <button
                type="button"
                className="q-btn ghost q-inline-end q-mono q-muted"
                onClick={copyDataDir}
              >
                <span>~/.rein</span>
                {copied ? (
                  <CheckIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
                ) : (
                  <CopyIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                )}
              </button>
            </Tip>
          </div>
        </div>
      </AboutSettings>
    </div>
  );
}

/**
 * What the OS says about the login item.
 *
 * `unsupported` is not an error: a desktop build without the autostart plugin
 * has no real state to show, so the row is left out instead of offering a
 * switch that cannot work. Every other read failure is a real problem and is
 * shown as an error line with the row, rather than hidden as if the plugin
 * were missing.
 */
type AutostartState =
  | { status: "loading" }
  | { status: "ready"; enabled: boolean }
  | { status: "unsupported" }
  | { status: "error"; error: string };

/**
 * Whether an autostart read failed because this shell simply has no plugin.
 *
 * Only the shell's own "no such plugin/command" answer counts. A permission
 * error, a refused command or anything else the OS reports is a failure the
 * person should see, not a reason to pretend the setting does not exist.
 */
export function autostartUnsupported(message: string): boolean {
  // A missing plugin or command is the only shape that means "this build
  // cannot offer the setting". A permission or capability denial ("not
  // allowed") comes from a plugin that is present, so the row must stay and
  // say what failed instead of vanishing.
  const missing =
    /(?:plugin[: ][\w-]+|unknown plugin|plugin)\b[^\n]*\b(?:not found|not installed|does not exist|unknown)\b/i;
  return (
    missing.test(message) ||
    /(?:command|plugin) not found/i.test(message) ||
    /no such (?:command|plugin)/i.test(message)
  );
}

/**
 * Settings → General → Startup: the login item and the tray.
 *
 * Both switches read the real OS state. The autostart row appears only after
 * that state is known, and stays hidden when the plugin is unavailable; a
 * fake "off" during the read would claim a setting the person never chose.
 */
export function StartupSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const shell = useMemo(desktopShellBridge, []);
  const [autostart, setAutostart] = useState<AutostartState>({ status: "loading" });
  const [shellSettings, setShellSettings] = useState<ShellSettings | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!shell) return;
    let cancelled = false;
    void shell
      .autostartEnabled()
      .then((enabled) => {
        if (!cancelled) setAutostart({ status: "ready", enabled });
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        const reason = describeError(cause);
        if (autostartUnsupported(reason)) {
          // A shell without the plugin is not a failed read; there is simply
          // no login item to control here.
          setAutostart({ status: "unsupported" });
          return;
        }
        // Anything else (a blocked permission, a refused command) is a real
        // failure: keep the row and say what went wrong. The reason lives on
        // this row's state, so toggling the tray or a later autostart write
        // does not erase why the read failed.
        setAutostart({ status: "error", error: reason });
      });
    void shell
      .shellSettings()
      .then((settings) => {
        if (!cancelled) setShellSettings(settings);
      })
      .catch((cause: unknown) => {
        if (!cancelled) setError(describeError(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [shell]);

  const changeAutostart = async (next: boolean) => {
    if (!shell || autostart.status !== "ready") return;
    setError(null);
    try {
      await shell.setAutostart(next);
      setAutostart({ status: "ready", enabled: await shell.autostartEnabled() });
    } catch (cause) {
      setError(describeError(cause));
    }
  };

  const changeTray = async (next: boolean) => {
    if (!shell) return;
    setError(null);
    try {
      setShellSettings(await shell.setKeepInTray(next));
    } catch (cause) {
      setError(describeError(cause));
    }
  };

  const quit = async () => {
    if (!shell) return;
    setError(null);
    try {
      await shell.quit();
    } catch (cause) {
      setError(describeError(cause));
    }
  };

  if (!shell) return null;

  const trayAvailable = shellSettings?.tray_available === true;
  const keepInTray = trayAvailable && shellSettings?.keep_in_tray === true;
  // Closing never quits; say where the window goes, as the shell decided it.
  const closeHint =
    shellSettings === null
      ? null
      : shellSettings.close_target === "tray"
        ? t("startup.closeTray")
        : shellSettings.close_target === "dock"
          ? t("startup.closeDock")
          : trayAvailable
            ? t("startup.closeTaskbar")
            : t("startup.trayMissing", { shortcut: chordText(QUIT_BINDING) });

  return (
    <div className="q-group">
      <h2>{t("startup.title")}</h2>
      {autostart.status !== "unsupported" ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("startup.openAtLogin")}</div>
            {autostart.status === "error" ? (
              <div className="s" role="alert" style={{ color: "var(--danger)" }}>
                {autostart.error}
              </div>
            ) : (
              <div className="s">{t("startup.openAtLoginHint")}</div>
            )}
          </div>
          <div className="ctl">
            {autostart.status === "loading" ? (
              <SwitchSkeleton label={t("common:checking")} />
            ) : autostart.status === "ready" ? (
              <Toggle
                checked={autostart.enabled}
                label={t("startup.openAtLogin")}
                onChange={(next) => void changeAutostart(next)}
              />
            ) : null}
          </div>
        </div>
      ) : null}
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("startup.keepInTray")}</div>
          {closeHint ? <div className="s">{closeHint}</div> : null}
        </div>
        <div className="ctl">
          <Toggle
            checked={keepInTray}
            disabled={shellSettings === null || !trayAvailable}
            label={t("startup.keepInTray")}
            onChange={(next) => void changeTray(next)}
          />
        </div>
      </div>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("startup.quit")}</div>
          <div className="s">{t("startup.quitHint", { shortcut: chordText(QUIT_BINDING) })}</div>
        </div>
        <div className="ctl">
          <button type="button" className="q-btn secondary" onClick={() => void quit()}>
            {t("startup.quit")}
          </button>
        </div>
      </div>
      {error ? (
        <p className="q-field-note" role="alert" style={{ color: "var(--danger)" }}>
          {error}
        </p>
      ) : null}
    </div>
  );
}

function ChatForm() {
  const { t } = useTranslation(["settings", "common", "thread"]);
  const followUp = useFollowUpBehavior();
  const multiline = useMultilineEnter();
  const toolCalls = useToolCallMode();
  const toolCallOptions = TOOL_CALL_MODES.map((mode) => ({
    value: mode,
    label: t(`thread:toolCallModes.${toolCallModeKey(mode)}`),
  }));
  return (
    <div className="q-form">
      <h1>{t("chat.title")}</h1>
      <p className="lead">{t("chat.lead")}</p>
      <div className="q-group">
        <h2>{t("chat.followUp")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t" id="follow-up-label">
              {t("chat.sendWhileWorking")}
            </div>
            <div className="s">{t("chat.sendWhileWorkingHint")}</div>
          </div>
          <div className="ctl">
            <SegmentedControl
              aria-labelledby="follow-up-label"
              value={followUp}
              onValueChange={(value) => {
                if (value === "queue" || value === "steer") setFollowUpBehavior(value);
              }}
            >
              <SegmentedControlItem value="queue">{t("chat.queue")}</SegmentedControlItem>
              <SegmentedControlItem value="steer">{t("chat.steer")}</SegmentedControlItem>
            </SegmentedControl>
          </div>
        </div>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("chat.enterNewLine")}</div>
            <div className="s">
              {multiline ? t("chat.enterNewLineOn") : t("chat.enterNewLineOff")}
            </div>
          </div>
          <div className="ctl">
            <Toggle
              checked={multiline}
              label={t("chat.enterNewLine")}
              onChange={setMultilineEnter}
            />
          </div>
        </div>
      </div>
      <PromptModelSettings />
      <div className="q-group">
        <h2>{t("chat.toolCalls")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("chat.toolCallsInChat")}</div>
            <div className="s">{t(`thread:toolCallModes.${toolCallModeKey(toolCalls)}Hint`)}</div>
          </div>
          <div className="ctl">
            <ChipSelect<ToolCallMode>
              label={t("chat.toolCallsInChat")}
              value={toolCalls}
              options={toolCallOptions}
              onChange={setToolCallMode}
            />
          </div>
        </div>
      </div>
    </div>
  );
}

/**
 * Settings → Appearance → Language. The choice applies to this device at once;
 * System follows the browser or OS language when rein has it, else English.
 * Each language is named in its own script so a reader can find theirs from
 * any current language.
 */
function LanguageField() {
  const { t } = useTranslation(["settings", "common"]);
  const preference = useLocalePreference();
  const active = useActiveLocale();
  const options: Array<{ value: LocalePreference; label: string; hint?: string }> = [
    { value: "system", label: t("appearance.languageSystem"), hint: LOCALE_NAMES[systemLocale()] },
    ...LOCALES.map((locale) => ({ value: locale, label: LOCALE_NAMES[locale] })),
  ];
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t" id="language-label">
          {t("appearance.interfaceLanguage")}
        </div>
        <div className="s">
          {preference === "system"
            ? t("appearance.languageFollowsSystem", { language: LOCALE_NAMES[active] })
            : t("appearance.languageThisDevice")}
        </div>
      </div>
      <div className="ctl">
        <ChipSelect<LocalePreference>
          label={t("appearance.interfaceLanguage")}
          value={preference}
          options={options}
          onChange={(next) => void setLocalePreference(next)}
        />
      </div>
    </div>
  );
}

function AppearanceForm() {
  const { t } = useTranslation(["settings", "common"]);
  const theme = useApp((state) => state.ui.theme);
  const terminalMatches = useTerminalMatchesApp();
  const terminalScreenReader = useTerminalScreenReader();
  const renderMath = useMathRendering();
  return (
    <div className="q-form">
      <h1>{t("appearance.title")}</h1>
      <p className="lead">{t("appearance.lead")}</p>
      <div className="q-group q-settings-visual">
        <h2>{t("appearance.theme")}</h2>
        <div className="q-settings-split">
          <AppearancePreview />
          <div className="q-theme-options">
            <ThemePicker />
            <div className="q-field">
              <div className="lab">
                <div className="t" id="color-scheme-label">
                  {t("appearance.colorScheme")}
                </div>
                <div className="s">
                  {theme === "system"
                    ? t("appearance.followsSystem")
                    : theme === "light"
                      ? t("appearance.alwaysLight")
                      : t("appearance.alwaysDark")}
                </div>
              </div>
              <div className="ctl">
                <SegmentedControl
                  aria-labelledby="color-scheme-label"
                  value={theme}
                  onValueChange={(value) => {
                    if (value) setTheme(value as Theme);
                  }}
                >
                  {SCHEMES.map((scheme) => (
                    <SegmentedControlItem key={scheme} value={scheme}>
                      {t(`appearance.schemes.${scheme}`)}
                    </SegmentedControlItem>
                  ))}
                </SegmentedControl>
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("appearance.terminal")}</div>
                <div className="s">
                  {terminalMatches ? t("appearance.terminalMatches") : t("appearance.alwaysDark")}
                </div>
              </div>
              <div className="ctl">
                <Toggle
                  checked={terminalMatches}
                  label={t("appearance.terminalToggle")}
                  onChange={setTerminalMatchesApp}
                />
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("appearance.terminalScreenReader")}</div>
                <div className="s">{t("appearance.terminalScreenReaderHint")}</div>
              </div>
              <div className="ctl">
                <Toggle
                  checked={terminalScreenReader}
                  label={t("appearance.terminalScreenReader")}
                  onChange={setTerminalScreenReader}
                />
              </div>
            </div>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("appearance.math")}</div>
                <div className="s">{t("appearance.mathHint")}</div>
              </div>
              <div className="ctl">
                <Toggle
                  checked={renderMath}
                  label={t("appearance.math")}
                  onChange={setMathRendering}
                />
              </div>
            </div>
          </div>
        </div>
      </div>
      <CustomThemeEditor />
      <MachineColorsSection />
      <CustomCssSection />
      <div className="q-group">
        <h2>{t("appearance.language")}</h2>
        <LanguageField />
      </div>
    </div>
  );
}

const NOTIFICATION_ROWS: NotificationSettingKey[] = ["approvals", "finishedTurns", "hostOffline"];

function NotificationsForm() {
  const { t } = useTranslation(["settings", "common"]);
  const channel = useMemo(notificationChannel, []);
  const settings = useNotificationSettings();
  const shell = secretShell();
  const phase = useRemote((state) => state.phase);
  const signedIn = useRemote((state) => state.user !== null);
  const linkedSupported = useRemote((state) => state.linkedSupported);
  const linkedMachineCount = useRemote((state) => state.linkedMachines.length);
  // Host presence comes from the relay for the machines this device is linked
  // to. A direct-only session has no signal for other hosts, so the row is
  // hidden rather than shown as a dead switch. Before the account has loaded
  // nothing is known yet, so neither the row nor the explanation appears (no
  // flash of "offline" before the first relay answer).
  const hostOffline = hostOfflineVisibility({
    phase,
    signedIn,
    linkedSupported,
    linkedMachineCount,
  });
  const relayPresence = hostOffline.kind === "available";
  // Signed in, and the account has not said which computers it links: the row
  // stands, off, since most accounts have one. It never pushes the rest down.
  const presencePending = signedIn && linkedSupported === null;
  const pageUnavailable = useBrowserNotificationsUnavailable();
  const [permission, setPermission] = useState<NotificationPermissionState | null>(null);
  const [error, setError] = useState<string | null>(null);
  const agentAlerts = useAgentAlerts();
  const daemonMachineId = useApp((state) => state.daemonMachineId);
  const daemonPaired = daemonMachineId !== null;
  const [device, setDevice] = useState<DeviceAlertsState | null>(null);
  const [deviceBusy, setDeviceBusy] = useState(false);
  const [liveUpdates, setLiveUpdates] = useState(deviceLiveUpdatesEnabled);
  const [finishedAlerts, setFinishedAlerts] = useState(deviceFinishedAlertsEnabled);
  const alertsShell = deviceAlertsShell();
  const liveShell = deviceLiveUpdatesSupported();
  const [glance, setGlance] = useState<GlanceSupport | null>(null);
  const [liveActivity, setLiveActivity] = useState(glanceLiveActivityEnabled);

  useEffect(() => {
    if (!alertsShell) return;
    let cancelled = false;
    void glanceSupport().then((support) => {
      if (!cancelled) setGlance(support);
    });
    return () => {
      cancelled = true;
    };
  }, [alertsShell]);

  const owner = useApp(() => frontOwner());
  // biome-ignore lint/correctness/useExhaustiveDependencies: another computer in front has its own
  useEffect(() => {
    void loadAgentAlertSettings();
  }, [owner]);

  useEffect(() => {
    if (!alertsShell) return;
    if (!signedIn) {
      setDevice(null);
      return;
    }
    let cancelled = false;
    void readDeviceAlerts().then((state) => {
      if (!cancelled) setDevice(state);
    });
    return () => {
      cancelled = true;
    };
  }, [alertsShell, signedIn]);

  useEffect(() => {
    if (!channel) return;
    let cancelled = false;
    void channel
      .permission()
      .then((state) => {
        if (!cancelled) setPermission(state);
      })
      .catch((cause: unknown) => {
        if (!cancelled) {
          setPermission("unknown");
          setError(describeError(cause));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [channel]);

  const change = async (key: NotificationSettingKey, next: boolean) => {
    if (!channel) return;
    setError(null);
    if (next) {
      try {
        const state = await channel.requestPermission();
        setPermission(state);
        // The desktop shell cannot report a permission; the OS still decides
        // whether a notification appears, so the switch is allowed to mean
        // "ask for this" there. A browser that refused keeps the stored
        // preference but shows no switch at all.
        if (state === "granted" || state === "unknown") {
          setNotificationSetting(key, true);
        }
        return;
      } catch (cause) {
        setError(describeError(cause));
        return;
      }
    }
    setNotificationSetting(key, next);
  };

  const changeAgentAlerts = async (next: boolean) => {
    if (next && !signedIn && !daemonPaired) return;
    await setAgentAlertsEnabled(next);
  };

  const changeLiveActivity = (next: boolean) => {
    setLiveActivity(next);
    setGlanceLiveActivity(next);
  };

  const changeLiveUpdates = (next: boolean) => {
    setLiveUpdates(next);
    void setDeviceLiveUpdates(next);
  };

  const changeFinishedAlerts = async (next: boolean) => {
    if (deviceBusy) return;
    setFinishedAlerts(next);
    setDeviceBusy(true);
    try {
      setDevice(await setDeviceFinishedAlerts(next));
    } finally {
      setDeviceBusy(false);
    }
  };

  const changeDeviceAlerts = async (next: boolean) => {
    if (deviceBusy) return;
    setDeviceBusy(true);
    try {
      setDevice(next ? await enableDeviceAlerts() : await disableDeviceAlerts());
    } catch (cause) {
      // Never leave the row frozen: a failed turn-on reports why and stays off.
      const state = await readDeviceAlerts();
      setDevice({ ...state, enabled: false, error: describeError(cause) });
    } finally {
      setDeviceBusy(false);
    }
  };

  const rows =
    relayPresence || presencePending
      ? NOTIFICATION_ROWS
      : NOTIFICATION_ROWS.filter((row) => row !== "hostOffline");
  const availabilityNote = deviceAvailabilityNote(device);
  const deviceOn = device?.enabled === true && device.permission === "granted";
  // A Connect server that cannot mute them sends every finished turn.
  const relayTooOldToMute = device?.canMuteFinished === false;
  const finishedShown = finishedAlerts || relayTooOldToMute;

  return (
    <div className="q-form">
      <h1>{t("notifications.title")}</h1>
      <p className="lead">{t("notifications.lead")}</p>
      {channel ? (
        <div className="q-group">
          <h2>{t("notifications.onThisDevice")}</h2>
          {rows.map((row) => (
            <div className="q-field" key={row}>
              <div className="lab">
                <div className="t">{t(`notifications.rows.${row}.title`)}</div>
                <div className="s">{t(`notifications.rows.${row}.subtitle`)}</div>
              </div>
              <div className="ctl">
                {permission === null ? (
                  <SwitchSkeleton label={t("common:checking")} />
                ) : permission === "denied" ? (
                  <span className="q-muted">{t("notifications.blocked")}</span>
                ) : (
                  <Toggle
                    checked={displayedNotificationSetting(permission, settings[row])}
                    label={t(`notifications.rows.${row}.label`)}
                    disabled={row === "hostOffline" && !relayPresence}
                    onChange={(next) => void change(row, next)}
                  />
                )}
              </div>
            </div>
          ))}
          {hostOffline.kind === "no-links" || hostOffline.kind === "relay-too-old" ? (
            <p className="q-field-note q-muted">
              {hostOffline.kind === "relay-too-old"
                ? t("notifications.relayTooOld")
                : t("notifications.noLinks")}
            </p>
          ) : null}
          {channel.kind === "browser" && pageUnavailable ? (
            <p className="q-field-note q-muted" role="status">
              {t("notifications.pageUnavailable")}
            </p>
          ) : null}
          {error ? (
            <p className="q-field-note" role="alert" style={{ color: "var(--danger)" }}>
              {error}
            </p>
          ) : null}
        </div>
      ) : (
        <div className="q-group">
          <h2>{t("notifications.onThisDevice")}</h2>
          <p className="lead">
            {shell === "mobile"
              ? t("notifications.mobileUnsupported")
              : t("notifications.browserUnsupported")}
          </p>
        </div>
      )}
      <div className="q-group">
        <h2>{t("notifications.phoneAlerts")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("notifications.agentAlerts")}</div>
            <div className="s">{t("notifications.agentAlertsHint")}</div>
          </div>
          <div className="ctl">
            <Toggle
              checked={agentAlerts.enabled === true}
              label={t("notifications.agentAlerts")}
              disabled={
                !agentAlertsSwitchEnabled(
                  agentAlerts.enabled,
                  agentAlerts.saving,
                  signedIn || daemonPaired,
                )
              }
              onChange={(next) => void changeAgentAlerts(next)}
            />
          </div>
        </div>
        {/* What failed takes the note's place: it is about the same switch. */}
        {agentAlerts.error ? (
          <p className="q-field-note" role="alert" style={{ color: "var(--danger)" }}>
            {agentAlerts.error}
          </p>
        ) : (
          <p className="q-field-note q-muted">{agentAlertsAvailabilityText(daemonPaired)}</p>
        )}
        {alertsShell ? (
          <>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("notifications.deviceNotifications")}</div>
                <div className="s">
                  {deviceStatusLine(device, signedIn) ?? (
                    <LoadingState label={t("common:checking")}>
                      <Skeleton width={200} height={9} style={{ marginBlock: 3 }} />
                    </LoadingState>
                  )}
                </div>
              </div>
              <div className="ctl">
                <Toggle
                  checked={deviceOn}
                  label={t("notifications.deviceNotifications")}
                  disabled={!deviceToggleUsable(device, signedIn, deviceBusy)}
                  onChange={(next) => void changeDeviceAlerts(next)}
                />
              </div>
            </div>
            {deviceOn ? (
              <div className="q-field">
                <div className="lab">
                  <div className="t">{t("notifications.finishedAlerts")}</div>
                  <div className="s">
                    {relayTooOldToMute
                      ? t("notifications.finishedAlertsRelayTooOld")
                      : t("notifications.finishedAlertsHint")}
                  </div>
                </div>
                <div className="ctl">
                  <Toggle
                    checked={finishedShown}
                    label={t("notifications.finishedAlertsLabel")}
                    disabled={device.canMuteFinished !== true || deviceBusy}
                    onChange={(next) => void changeFinishedAlerts(next)}
                  />
                </div>
              </div>
            ) : null}
            {liveShell ? (
              <div className="q-field">
                <div className="lab">
                  <div className="t">{t("notifications.liveUpdates")}</div>
                  <div className="s">{t("notifications.liveUpdatesHint")}</div>
                </div>
                <div className="ctl">
                  <Toggle
                    checked={liveUpdates}
                    label={t("notifications.liveUpdates")}
                    disabled={!deviceLiveUpdatesUsable(device)}
                    onChange={changeLiveUpdates}
                  />
                </div>
              </div>
            ) : null}
            {glance?.liveActivities ? (
              <div className="q-field">
                <div className="lab">
                  <div className="t">{t("notifications.liveActivity")}</div>
                  <div className="s">
                    {glance.liveActivitiesAllowed
                      ? t("notifications.liveActivityHint")
                      : t("notifications.liveActivityBlocked")}
                  </div>
                </div>
                <div className="ctl">
                  <Toggle
                    checked={liveActivity && glance.liveActivitiesAllowed}
                    label={t("notifications.liveActivity")}
                    disabled={!glance.liveActivitiesAllowed}
                    onChange={changeLiveActivity}
                  />
                </div>
              </div>
            ) : null}
            {liveShell &&
            deviceOn &&
            liveUpdates &&
            !finishedShown &&
            device.clearsMuted === false ? (
              <p className="q-field-note q-muted">{t("notifications.finishedAlertsLive")}</p>
            ) : null}
            {liveShell && !deviceLiveUpdatesUsable(device) ? (
              <p className="q-field-note q-muted">{t("notifications.liveUpdatesNeedDevice")}</p>
            ) : null}
            {device?.permission === "denied" ? (
              <p className="q-field-note q-muted">{t("notifications.deviceBlocked")}</p>
            ) : null}
            {device?.available === false ? (
              <p className="q-field-note q-muted">{t("notifications.buildCannotReceive")}</p>
            ) : null}
            {availabilityNote ? <p className="q-field-note q-muted">{availabilityNote}</p> : null}
            {device?.error ? (
              <p className="q-field-note" role="alert" style={{ color: "var(--danger)" }}>
                {device.error}
              </p>
            ) : null}
          </>
        ) : null}
      </div>
      <HomeWidgetsSettings />
    </div>
  );
}

function ShortcutRow({
  command,
  recording,
  onRecord,
}: {
  command: CommandSpec;
  recording: boolean;
  onRecord: (id: CommandId | null) => void;
}) {
  useKeybindingsVersion();
  const { t } = useTranslation(["settings", "common"]);
  const [error, setError] = useState<string | null>(null);
  const customized = isCustomized(command.id);
  const name = commandName(command.id);
  const unbound = bindingFor(command.id) === "";
  // Its default is held by a binding saved on another command.
  const taken = defaultTakenBy(command.id);
  // What Reset gives: the default, a fallback, or nothing when all are taken.
  const afterReset = bindingAfterReset(command.id);

  useEffect(() => {
    if (!recording) return;
    setError(null);
    setUi({ recordingShortcut: true });
    const onKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape" && !event.metaKey && !event.ctrlKey) {
        onRecord(null);
        return;
      }
      if (["Control", "Meta", "Shift", "Alt", "AltGraph"].includes(event.key)) return;
      const chord = chordFromEvent(event);
      if (!chord) {
        setError(
          isApplePlatform
            ? i18n.t("settings:shortcuts.holdCmd")
            : i18n.t("settings:shortcuts.holdCtrl"),
        );
        return;
      }
      const result = rebind(command.id, formatChord(chord));
      if (result.ok) onRecord(null);
      else setError(result.reason);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      setUi({ recordingShortcut: false });
    };
  }, [recording, command.id, onRecord]);

  return (
    <div className="q-field">
      <div className="lab">
        <div className="t" style={{ fontWeight: 400 }}>
          {name}
        </div>
        {error ? (
          <div className="s" role="alert" style={{ color: "var(--danger)" }}>
            {error}
          </div>
        ) : recording ? (
          <div className="s">{t("shortcuts.pressNew")}</div>
        ) : taken ? (
          <div className="s">
            {t("shortcuts.defaultTaken", {
              shortcut: chordText(taken.binding),
              command: taken.by === "windowCapture" ? t("capture.title") : commandName(taken.by),
            })}
          </div>
        ) : null}
      </div>
      <div className="ctl">
        {customized && !recording ? (
          <Tip
            label={
              afterReset
                ? t("shortcuts.resetTitle", { shortcut: chordText(afterReset) })
                : t("shortcuts.resetTitleUnset")
            }
            type="description"
          >
            <button
              type="button"
              className="q-btn ghost"
              style={{ height: 24 }}
              onClick={() => resetBinding(command.id)}
              aria-label={
                afterReset
                  ? t("shortcuts.resetLabel", { command: name, shortcut: chordText(afterReset) })
                  : t("shortcuts.resetLabelUnset", { command: name })
              }
            >
              {t("common:reset")}
            </button>
          </Tip>
        ) : null}
        <button
          type="button"
          className={`q-keybind${recording ? " on" : ""}`}
          aria-label={
            recording
              ? t("shortcuts.recordingLabel", { command: name })
              : t("shortcuts.changeLabel", {
                  command: name,
                  shortcut: unbound ? t("shortcuts.notSet") : shortcutText(command.id),
                })
          }
          aria-pressed={recording}
          onClick={() => onRecord(recording ? null : command.id)}
        >
          {recording ? (
            <span className="q-faint">{t("shortcuts.pressKeys")}</span>
          ) : unbound ? (
            <span className="q-faint">{t("shortcuts.notSet")}</span>
          ) : (
            <ShortcutCaps command={command.id} />
          )}
        </button>
      </div>
    </div>
  );
}

/**
 * The groups in two columns of about one length: the longest group alone if
 * it outweighs the rest. The split is fixed rather than CSS columns, which
 * would move a group across while a row grows to take a new shortcut.
 */
const SHORTCUT_COLUMNS = (() => {
  // A heading and the gap over it take about two rows.
  const size = (group: CommandGroup) =>
    COMMANDS.filter((command) => command.group === group).length + 2;
  const longest = [...COMMAND_GROUPS].sort((a, b) => size(b) - size(a))[0];
  const left: CommandGroup[] = [];
  const right: CommandGroup[] = [];
  let balance = longest ? size(longest) : 0;
  for (const group of COMMAND_GROUPS) {
    if (group === longest) right.push(group);
    else if (balance > 0) {
      left.push(group);
      balance -= size(group);
    } else {
      right.push(group);
      balance += size(group);
    }
  }
  return [left, right];
})();

function ShortcutsForm() {
  useKeybindingsVersion();
  const { t } = useTranslation(["settings", "common"]);
  const [recording, setRecording] = useState<CommandId | null>(null);
  const anyCustom = COMMANDS.some((command) => isCustomized(command.id));
  return (
    <div className="q-form">
      <div className="q-form-head">
        <div>
          <h1>{t("shortcuts.title")}</h1>
          <p className="lead">
            {isApplePlatform ? t("shortcuts.leadCmd") : t("shortcuts.leadCtrl")}
          </p>
        </div>
        {anyCustom ? (
          <div>
            <button type="button" className="q-btn secondary" onClick={resetAllBindings}>
              {t("common:resetAll")}
            </button>
          </div>
        ) : null}
      </div>
      <div className="q-keys">
        {SHORTCUT_COLUMNS.map((groups) => (
          <div key={groups[0]}>
            {groups.map((group) => (
              <div className="q-group" key={group}>
                <h2>{commandGroupName(group)}</h2>
                {COMMANDS.filter((command) => command.group === group).map((command) => (
                  <ShortcutRow
                    key={command.id}
                    command={command}
                    recording={recording === command.id}
                    onRecord={setRecording}
                  />
                ))}
              </div>
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}

const FORMS: Record<string, () => React.ReactNode> = {
  hosts: () => <LiveHostsForm />,
  devices: () => <LiveHostsForm pairing />,
  threads: () => (
    <ThreadSettings>
      <NewThreadDefaults />
      <AutoMachineSettings />
      <AutoSettleSettings />
      <RestartSettings />
      <KeepAwakeSettings />
      <SubagentLimitSettings />
      <SuggestionSettings />
      <SnoozeOptionsSettings />
      <SidebarThreadSettings />
      <ThreadRowSettings />
      <ArchivedThreads />
      {/* Last: it shows only once a computer says it has room to give back. */}
      <HistorySpaceSettings />
    </ThreadSettings>
  ),
  // One page title (the proxy form owns it) and one column: text generators
  // render as a group under the same page padding.
  // CLIProxyAPI and text generators, one section per computer (ADR-159).
  providers: ProxySettings,
  harnesses: HarnessSettings,
  worktrees: WorktreeSettings,
  projects: ProjectConfigSettings,
  schedules: SchedulesSettings,
  resume: AutoResumeSettings,
  forges: ForgeSettings,
  access: AccessSettings,
  "source-control": SourceControlSettings,
  general: GeneralForm,
  appearance: AppearanceForm,
  notifications: NotificationsForm,
  chat: ChatForm,
  voice: VoiceSettings,
  capture: CaptureSettings,
  shortcuts: ShortcutsForm,
  account: LiveAccountForm,
  labs: GuestSettingsForm,
  instructions: InstructionsSettings,
  memory: MemorySettingsForm,
  sync: SyncSettings,
  secrets: SecretsSettings,
};

/**
 * The computer-backed pages and how each takes the Settings scope (ADR-159).
 * Every other page is this device's own and shows no computer picker:
 * general, appearance, notifications, chat, voice, capture, shortcuts,
 * account and labs, plus hosts and devices, which list the computers
 * themselves.
 */
export const SCOPED_SECTIONS: ReadonlySet<string> = new Set([
  "threads",
  "resume",
  "harnesses",
  "worktrees",
  "projects",
  "providers",
  "source-control",
  "schedules",
  "forges",
  "instructions",
  "memory",
  "sync",
  "secrets",
  "access",
]);

/**
 * Static settings surfaces, ported from the approved prototype. With no
 * section, a phone lists the sections and a wider screen shows Hosts &
 * devices beside the sidebar's list.
 */
export function SettingsPage({ section }: { section?: string | undefined }) {
  const { t } = useTranslation(["settings", "common"]);
  const isPhone = useIsPhone();
  // The scope is Settings' own: leaving Settings starts the next visit on All computers.
  useEffect(() => beginSettingsVisit(), []);
  // Only visits to Settings need the two Tools pages ready from its navigation.
  useEffect(() => {
    if (import.meta.env.MODE === "test") return;
    const warm = () => {
      void Promise.allSettled([preloadPanes.mcp(), preloadPanes.skills()]);
    };
    if (typeof window.requestIdleCallback === "function") {
      const handle = window.requestIdleCallback(warm, { timeout: 2_000 });
      return () => window.cancelIdleCallback?.(handle);
    }
    const timer = window.setTimeout(warm, 800);
    return () => window.clearTimeout(timer);
  }, []);
  if (isPhone && !section) return <PhoneSettingsIndex />;
  const key = section && FORMS[section] ? section : "hosts";
  const Form = FORMS[key] ?? (() => <LiveHostsForm />);
  const scoped = SCOPED_SECTIONS.has(key);

  return (
    <main className="q-main q-settings" aria-label={t("page.label")}>
      {/* Hosts & devices is a phone tab of its own; every other page opens from the Settings list. */}
      {isPhone && key !== "hosts" ? (
        <div className="q-ph-nav">
          <PhoneSettingsBack />
          <span className="ttl" />
          <span />
        </div>
      ) : null}
      {/* Keyed: another section starts at its own top, not where the last was left. */}
      <div key={key} className="q-page">
        <ChipSelectAlign value="end">
          {scoped ? (
            <>
              <SettingsScopeBar />
              <ScopedPage>
                <Form />
              </ScopedPage>
            </>
          ) : (
            <Form />
          )}
        </ChipSelectAlign>
      </div>
    </main>
  );
}
