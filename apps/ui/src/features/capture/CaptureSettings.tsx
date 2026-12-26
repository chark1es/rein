import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { KeyCaps } from "@/components/ui/kbd";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { i18n } from "@/lib/i18n";
import { commandName } from "@/lib/keybindingLabels";
import {
  chordFromEvent,
  chordKeys,
  chordText,
  formatChord,
  isApplePlatform,
  physicalKey,
} from "@/lib/keybindings";
import {
  type CapturePermission,
  type CapturePermissionKind,
  type CaptureStatus,
  type CaptureSettings as Settings,
  shortcutProblemOf,
  type WindowCaptureBridge,
  windowCaptureBridge,
} from "@/lib/platform/windowCapture";
import { setUi } from "@/lib/store/appStore";

import {
  type CaptureShortcutCheck,
  captureShortcutState,
  checkCaptureShortcut,
  reserveCaptureChord,
} from "./shortcut";

const DANGER = { color: "var(--danger)" } as const;

/** What a desktop shortcut runs to capture, where apps cannot set one. */
const CAPTURE_COMMAND = "rein --capture-window";

function problemText(check: Exclude<CaptureShortcutCheck, { ok: true }>): string {
  if (check.problem === "in_app") {
    return i18n.t("settings:capture.shortcut.inApp", { command: commandName(check.command) });
  }
  return i18n.t(`settings:capture.shortcut.problems.${check.problem}`);
}

/** The shortcut and how to change it. */
function ShortcutField({
  status,
  onSave,
}: {
  status: CaptureStatus;
  onSave: (shortcut: string) => Promise<string | null>;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [recording, setRecording] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const binding = status.settings.shortcut;
  const disabled = !status.supported;

  useEffect(() => {
    if (!recording) return;
    setError(null);
    setUi({ recordingShortcut: true });
    const onKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape" && !event.metaKey && !event.ctrlKey) {
        setRecording(false);
        return;
      }
      if (["Control", "Meta", "Shift", "Alt", "AltGraph"].includes(event.key)) return;
      // The shell registers it with the system: macOS takes a key by its
      // place, Windows by what the layout types with it.
      const chord = chordFromEvent(event, isApplePlatform ? physicalKey : undefined);
      if (!chord?.mod) {
        setError(
          isApplePlatform
            ? i18n.t("settings:shortcuts.holdCmd")
            : i18n.t("settings:shortcuts.holdCtrl"),
        );
        return;
      }
      const next = formatChord(chord);
      const check = checkCaptureShortcut(next, isApplePlatform);
      if (!check.ok) {
        setError(problemText(check));
        return;
      }
      setRecording(false);
      void onSave(next).then((problem) => setError(problem));
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      setUi({ recordingShortcut: false });
    };
  }, [recording, onSave]);

  const state = captureShortcutState(status);
  const taken = status.settings.enabled && status.shortcut_error === "taken";
  // A chord that would not let go keeps its keys while capture is off too.
  const stuck = status.shortcut_stuck === true;
  // The Wayland desktop's own words for the keys it bound, shown alone.
  const desktop =
    state.kind === "live" || state.kind === "clash" || state.kind === "unverified"
      ? state.desktop
      : null;
  // On Windows, Ctrl+Alt is AltGr on many layouts.
  const altGr = status.platform === "windows" && binding.split("+").includes("alt");
  let hint: string;
  if (error) hint = error;
  else if (recording) hint = t("shortcuts.pressNew");
  // A taken chord and a stuck older one are said together: each needs its
  // own fix (another choice, a restart).
  else if (taken && stuck) hint = `${t("capture.shortcut.taken")} ${t("capture.shortcut.stuck")}`;
  else if (taken) hint = t("capture.shortcut.taken");
  else if (stuck) hint = t("capture.shortcut.stuck");
  else if (state.kind === "pending") hint = t("capture.shortcut.pending");
  else if (state.kind === "clash") {
    hint = t("capture.shortcut.clash", {
      trigger: state.desktop,
      command: commandName(state.command),
    });
  } else if (state.kind === "unverified") {
    hint = t("capture.shortcut.unverified", { trigger: state.desktop });
  } else if (desktop) hint = t("capture.shortcut.boundByDesktop");
  else if (status.registrar === "portal") hint = t("capture.shortcut.portal");
  else if (altGr) hint = `${t("capture.shortcut.hint")} ${t("capture.shortcut.altGr")}`;
  else hint = t("capture.shortcut.hint");
  const alarming = error !== null || taken || stuck || state.kind === "clash";

  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t("capture.shortcut.label")}</div>
        <div
          className="s"
          role={alarming ? "alert" : undefined}
          style={alarming ? DANGER : undefined}
        >
          {hint}
        </div>
      </div>
      <div className="ctl">
        <button
          type="button"
          className={`q-keybind${recording ? " on" : ""}`}
          disabled={disabled}
          aria-label={
            recording
              ? t("capture.shortcut.recording")
              : t("capture.shortcut.change", { shortcut: desktop ?? chordText(binding) })
          }
          aria-pressed={recording}
          onClick={() => setRecording((value) => !value)}
        >
          {recording ? (
            <span className="q-faint">{t("shortcuts.pressKeys")}</span>
          ) : desktop ? (
            <span className="text-sm">{desktop}</span>
          ) : (
            <KeyCaps value={chordKeys(binding).join(" ")} />
          )}
        </button>
      </div>
    </div>
  );
}

function PermissionRow({
  kind,
  state,
  bridge,
  onStatus,
}: {
  kind: CapturePermissionKind;
  state: CapturePermission;
  bridge: WindowCaptureBridge;
  onStatus: (status: CaptureStatus) => void;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const [error, setError] = useState<string | null>(null);
  const granted = state === "granted";
  return (
    <div className="q-field">
      <div className="lab">
        <div className="t">{t(`capture.permissions.${kind}.label`)}</div>
        <div className="s" role={error ? "alert" : undefined} style={error ? DANGER : undefined}>
          {error ?? t(`capture.permissions.${kind}.${granted ? "granted" : "needed"}`)}
        </div>
      </div>
      <div className="ctl flex flex-wrap items-center justify-end gap-2">
        {granted ? (
          <span className="q-badge ok">{t("capture.permissions.allowed")}</span>
        ) : (
          <>
            <button
              type="button"
              className="q-btn ghost"
              onClick={() => {
                setError(null);
                void bridge.openSettings(kind).catch(() => setError(t("capture.errors.open")));
              }}
            >
              {t("capture.permissions.openSettings")}
            </button>
            <button
              type="button"
              className="q-btn secondary"
              onClick={() => {
                setError(null);
                void bridge
                  .request(kind)
                  .then(onStatus)
                  .catch(() => setError(t("capture.errors.request")));
              }}
            >
              {t("capture.permissions.ask")}
            </button>
          </>
        )}
      </div>
    </div>
  );
}

function PermissionsGroup({
  status,
  bridge,
  onStatus,
}: {
  status: CaptureStatus;
  bridge: WindowCaptureBridge;
  onStatus: (status: CaptureStatus) => void;
}) {
  const { t } = useTranslation("settings");
  if (status.platform === "x11") return null;
  return (
    <div className="q-group">
      <h2>{t("capture.groups.permissions")}</h2>
      {status.platform === "macos" &&
      (status.screen_recording !== "granted" || status.accessibility !== "granted") ? (
        <p className="desc">{t("capture.permissions.macosNote")}</p>
      ) : null}
      {status.platform === "macos" ? (
        <>
          <PermissionRow
            kind="screen_recording"
            state={status.screen_recording}
            bridge={bridge}
            onStatus={onStatus}
          />
          <PermissionRow
            kind="accessibility"
            state={status.accessibility}
            bridge={bridge}
            onStatus={onStatus}
          />
        </>
      ) : (
        <p className="desc">
          {status.platform === "windows"
            ? t("capture.permissions.windows")
            : t("capture.permissions.wayland")}
        </p>
      )}
    </div>
  );
}

/** Settings → Window capture (desktop only). */
export function CaptureSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const [bridge, setBridge] = useState<WindowCaptureBridge | null | undefined>(undefined);
  const [status, setStatus] = useState<CaptureStatus | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void windowCaptureBridge().then((found) => {
      if (cancelled) return;
      setBridge(found);
      if (!found) return;
      found
        .status()
        .then((next) => {
          if (!cancelled) setStatus(next);
        })
        .catch(() => {
          if (!cancelled) setError(t("capture.errors.load"));
        });
    });
    return () => {
      cancelled = true;
    };
  }, [t]);

  // Coming back from System Settings: read the permissions again. The
  // portal's answer arrives on its own: read the status when it does.
  useEffect(() => {
    if (!bridge) return;
    let cancelled = false;
    let stop: (() => void) | null = null;
    const read = () =>
      void bridge
        .status()
        .then((next) => {
          if (!cancelled) setStatus(next);
        })
        .catch(() => undefined);
    const refresh = () => {
      if (document.visibilityState !== "hidden") read();
    };
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    void bridge.onStatus(read).then((unlisten) => {
      if (cancelled) unlisten();
      else stop = unlisten;
    });
    return () => {
      cancelled = true;
      stop?.();
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [bridge]);

  // While capture is on, no rein command may take its chord.
  useEffect(() => {
    if (status) reserveCaptureChord(status);
  }, [status]);

  const save = useCallback(
    async (patch: Partial<Settings>): Promise<string | null> => {
      if (!bridge || !status) return null;
      setError(null);
      const next = { ...status.settings, ...patch };
      // A rein command on the chord would stop working once it is global.
      if (next.enabled && !status.settings.enabled) {
        const check = checkCaptureShortcut(next.shortcut, isApplePlatform);
        if (!check.ok) {
          setError(problemText(check));
          return null;
        }
      }
      try {
        setStatus(await bridge.set(next, i18n.t("settings:capture.portalLabel")));
        return null;
      } catch (cause) {
        const problem = shortcutProblemOf(cause);
        if (problem) return i18n.t(`settings:capture.shortcut.problems.${problem}`);
        // Turning something off applies even when the save failed; show
        // what the shell runs with now.
        const turningOff =
          (status.settings.enabled && !next.enabled) ||
          (status.settings.include_app_text && !next.include_app_text);
        setError(t(turningOff ? "capture.errors.saveOff" : "capture.errors.save"));
        void bridge
          .status()
          .then(setStatus)
          .catch(() => undefined);
        return null;
      }
    },
    [bridge, status, t],
  );
  const saveShortcut = useCallback((shortcut: string) => save({ shortcut }), [save]);

  const header = (
    <>
      <h1>{t("capture.title")}</h1>
      <p className="lead">{t("capture.lead")}</p>
    </>
  );

  if (bridge === null) {
    return (
      <div className="q-form">
        {header}
        <div className="q-group">
          <p className="desc">{t("capture.desktopOnly")}</p>
        </div>
      </div>
    );
  }
  if (!bridge || !status) {
    return (
      <div className="q-form">
        {header}
        {error ? (
          <p className="s" role="alert" style={DANGER}>
            {error}
          </p>
        ) : (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={3} />
          </LoadingState>
        )}
      </div>
    );
  }

  const { settings } = status;
  const unsupported = !status.supported;
  return (
    <div className="q-form">
      {header}
      <div className="q-group">
        <h2>{t("capture.groups.capture")}</h2>
        {unsupported ? (
          <p className="desc" role="note">
            {t(status.platform === "x11" ? "capture.x11" : "capture.unsupported")}
          </p>
        ) : null}
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("capture.enable")}</div>
            <div className="s">{t("capture.enableHint")}</div>
          </div>
          <div className="ctl">
            <Switch
              checked={settings.enabled}
              disabled={unsupported}
              aria-label={t("capture.enable")}
              onCheckedChange={() => void save({ enabled: !settings.enabled })}
            />
          </div>
        </div>
        <ShortcutField status={status} onSave={saveShortcut} />
        {settings.enabled &&
        (status.shortcut_error === "portal_unavailable" || status.shortcut_error === "declined") ? (
          <p className="desc" role="note">
            {t(
              status.shortcut_error === "declined"
                ? "capture.shortcut.declined"
                : "capture.shortcut.portalUnavailable",
            )}{" "}
            <code>{CAPTURE_COMMAND}</code>
          </p>
        ) : null}
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("capture.appText")}</div>
            <div className="s">
              {status.platform === "wayland"
                ? t("capture.appTextWayland")
                : t("capture.appTextHint")}
            </div>
          </div>
          <div className="ctl">
            <Switch
              checked={settings.include_app_text}
              disabled={unsupported || status.platform === "wayland"}
              aria-label={t("capture.appText")}
              onCheckedChange={() => void save({ include_app_text: !settings.include_app_text })}
            />
          </div>
        </div>
        {error ? (
          <p className="s" role="alert" style={DANGER}>
            {error}
          </p>
        ) : null}
      </div>
      <div className="q-group">
        <h2>{t("capture.groups.privacy")}</h2>
        <p className="desc">{t("capture.privacy.upload")}</p>
        {status.platform === "wayland" ? (
          <p className="desc">{t("capture.privacy.wayland")}</p>
        ) : (
          <p className="desc">{t("capture.privacy.appText")}</p>
        )}
      </div>
      <PermissionsGroup status={status} bridge={bridge} onStatus={setStatus} />
    </div>
  );
}
