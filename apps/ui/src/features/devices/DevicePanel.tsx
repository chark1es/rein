/**
 * The right panel's Device tab (ADR-153): a simulator, emulator or Android
 * phone of the thread's computer, live, with a picker, Start and Stop, and
 * Home, Back, Recents and Rotate. Click to tap, drag to swipe, and type
 * while the screen has focus. iOS Simulators are view-only. On a phone the
 * same tab is in the panel sheet: view and tap. Watching needs the same
 * access as driving (a screen can show a person's own phone).
 *
 * The device shown is the one picked, or else the first running one, and
 * then it stays: a later listing never moves the view to another device. An
 * AVD keeps its place when it starts as an emulator serial (and back), and
 * an emulator serial another AVD took over is not the picked device. A
 * device that goes away leaves the picker asking for a new choice.
 *
 * Input goes only to a screen that is live. While the link is down, or the
 * watch has not drawn its first still on the new connection, the last still
 * stays on screen, dimmed, and taps, swipes and typing are dropped: the
 * device may show something else by now.
 *
 * An emulator is targeted only once its identity is confirmed
 * (`emulatorConfirmed`): after the page hid or showed, the tab closed, the
 * connection ended or another computer came to the front, its serial may
 * belong to another AVD until a new listing says otherwise. Until then it is
 * not watched, and screen input, the tool bar's keys, Rotate and Stop wait.
 * A phone or Simulator is known by its serial and stays live.
 */

import "./devices.css";

import {
  ArrowLeftIcon,
  CheckIcon,
  ChevronDownIcon,
  CircleIcon,
  PowerIcon,
  RefreshCwIcon,
  RotateCwIcon,
  SmartphoneIcon,
  SquareIcon,
} from "lucide-react";
import {
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type {
  DeviceInput,
  DeviceKey,
  DeviceStreamEnd,
  DeviceSummary,
  DevicesView,
  DeviceToolStatus,
  ProtoError,
  ThreadSummary,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords } from "@/lib/client/errors";
import { navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { useDeviceStream } from "./deviceStream";
import {
  emulatorConfirmed,
  refreshDevices,
  sendDeviceInput,
  startDevice,
  stopDevice,
  useDevices,
  useDevicesEnabled,
  useFrontClient,
} from "./devicesStore";

type Variant = "panel" | "phone";

/** A press that moves less than this share of the screen is a tap. */
const TAP_SLOP = 0.02;
/** A still press this long is a long press. */
const LONG_PRESS_MS = 450;
/** Typed characters wait this long for more before they are sent. */
const TYPE_FLUSH_MS = 120;

function wordsOf(error: ProtoError): string {
  const words = errorWords(error);
  return words.hint ? `${words.message} ${words.hint}` : words.message;
}

/** The device the view follows: its id, its AVD (an emulator's lasts across a start or stop) and its name. */
export type Picked = { id: string; avd: string | null; name: string };

/** The Android Virtual Device behind `device`, if it is one. */
export function avdOf(device: DeviceSummary): string | null {
  return device.avd ?? (device.id.startsWith("avd:") ? device.id.slice(4) : null);
}

export function pickedOf(device: DeviceSummary): Picked {
  return { id: device.id, avd: avdOf(device), name: device.name };
}

/**
 * The device to show. With nothing picked yet, the first running one (or the
 * first listed). With a pick, that device. An emulator is known by its AVD,
 * not its serial: a serial is reused when one emulator stops and another
 * starts, so the picked AVD is followed to whatever id it has now (and a
 * serial now reporting another AVD is not it). If it is gone, nothing, and
 * `lost`, so the view asks instead of switching to some other device, such
 * as a person's phone.
 */
export function pickDevice(
  devices: DeviceSummary[],
  picked: Picked | null,
): { device: DeviceSummary | null; lost: boolean } {
  if (!picked) {
    return {
      device: devices.find((device) => device.state === "running") ?? devices[0] ?? null,
      lost: false,
    };
  }
  let same: DeviceSummary | undefined;
  if (picked.avd) {
    const avd = devices.filter((device) => avdOf(device) === picked.avd);
    same =
      avd.find((device) => device.id === picked.id) ??
      avd.find((device) => device.state === "running") ??
      avd[0];
  } else {
    same = devices.find((device) => device.id === picked.id);
  }
  return same ? { device: same, lost: false } : { device: null, lost: true };
}

/** Whether the computer has no way to reach any device at all. */
export function nothingInstalled(view: DevicesView): boolean {
  const state = (tool: DeviceToolStatus["tool"]) =>
    view.tools.find((status) => status.tool === tool)?.state ?? "missing";
  return state("adb") !== "found" && state("simctl") !== "found";
}

function useDeviceLabels() {
  const { t } = useTranslation("devices");
  return {
    kind: (device: DeviceSummary) => t(`kind.${device.kind}`),
    state: (device: DeviceSummary) => t(`state.${device.state}`),
    platform: (device: DeviceSummary) =>
      device.os_version
        ? device.platform === "android"
          ? t("platform.androidVersion", { version: device.os_version })
          : device.os_version
        : t(`platform.${device.platform}`),
  };
}

function Picker({
  devices,
  current,
  onPick,
}: {
  devices: DeviceSummary[];
  current: DeviceSummary | null;
  onPick: (id: string) => void;
}) {
  const { t } = useTranslation("devices");
  const labels = useDeviceLabels();
  const android = devices.filter((device) => device.platform === "android");
  const ios = devices.filter((device) => device.platform === "ios");
  const group = (label: string, list: DeviceSummary[]) =>
    list.length === 0 ? null : (
      <>
        <MenuGroupLabel>{label}</MenuGroupLabel>
        {list.map((device) => (
          <MenuRadioItem
            key={device.id}
            value={device.id}
            closeOnSelect
            className="h-auto min-h-8 py-1.5"
          >
            <span className="q-dev-opt">
              <span className="q-dev-opt-t">{device.name}</span>
              <span className="q-dev-opt-s">
                {labels.kind(device)} · {labels.state(device)}
              </span>
            </span>
          </MenuRadioItem>
        ))}
      </>
    );
  return (
    <Menu>
      <MenuTrigger className="q-btn ghost sm q-dev-pick" aria-label={t("picker.label")}>
        <span
          className={cn("q-dev-dot", current?.state === "running" && "on")}
          aria-hidden="true"
        />
        <span className="q-dev-pick-t">{current ? current.name : t("picker.label")}</span>
        <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </MenuTrigger>
      <MenuContent align="start" className="w-64">
        <MenuRadioGroup value={current?.id ?? ""} onValueChange={(id: string) => onPick(id)}>
          {group(t("platform.android"), android)}
          {group(t("platform.ios"), ios)}
        </MenuRadioGroup>
      </MenuContent>
    </Menu>
  );
}

function KeyButton({
  label,
  icon,
  disabled,
  onPress,
}: {
  label: string;
  icon: ReactNode;
  disabled: boolean;
  onPress: () => void;
}) {
  return (
    <Tip label={label}>
      <button
        type="button"
        className="q-ibtn"
        aria-label={label}
        // aria-disabled keeps the button reachable, so its tooltip still says what it does.
        aria-disabled={disabled || undefined}
        onClick={() => {
          if (!disabled) onPress();
        }}
      >
        {icon}
      </button>
    </Tip>
  );
}

function endWords(
  t: (key: "stream.failed" | "stream.turnedOff" | "stream.gone") => string,
  ended: DeviceStreamEnd,
): string {
  if (ended.kind === "failed") return `${t("stream.failed")} ${ended.message}`;
  return t(ended.kind === "turned_off" ? "stream.turnedOff" : "stream.gone");
}

/** The live screen, its pointer and keyboard handling. */
function Screen({
  client,
  device,
  canDrive,
  confirmed,
  variant,
  onError,
}: {
  client: ReinClient;
  device: DeviceSummary;
  canDrive: boolean;
  /** Whether this device's identity is confirmed; an unconfirmed emulator is not watched or driven. */
  confirmed: boolean;
  variant: Variant;
  onError: (error: ProtoError | null) => void;
}) {
  const { t } = useTranslation("devices");
  const stream = useDeviceStream(client, device.id, confirmed, () =>
    emulatorConfirmed(client, device),
  );
  const imageRef = useRef<HTMLImageElement | null>(null);
  const press = useRef<{ x: number; y: number; at: number; id: number } | null>(null);
  const typed = useRef("");
  const flushTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Only a screen this connection's watch has drawn, of a device whose
  // identity is confirmed, takes input.
  const live = stream.status === "live" && confirmed;
  const canType = canDrive && device.accepts_input;
  const interactive = canType && live;
  const liveRef = useRef(live);
  liveRef.current = live;

  // The screen went stale: a press under way and typing not yet sent are
  // for a screen that may be gone, so they are dropped, not sent later.
  useEffect(() => {
    if (live) return;
    press.current = null;
    if (flushTimer.current) clearTimeout(flushTimer.current);
    flushTimer.current = null;
    typed.current = "";
  }, [live]);

  const send = (input: DeviceInput) => {
    if (!liveRef.current || !emulatorConfirmed(client, device)) return;
    void sendDeviceInput(client, device.id, input).then(onError);
  };

  const flush = () => {
    if (flushTimer.current) clearTimeout(flushTimer.current);
    flushTimer.current = null;
    const text = typed.current;
    typed.current = "";
    if (text) send({ type: "text", text });
  };
  useEffect(
    () => () => {
      if (flushTimer.current) clearTimeout(flushTimer.current);
    },
    [],
  );

  const point = (event: PointerEvent): { x: number; y: number } | null => {
    const rect = imageRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0 || rect.height === 0) return null;
    const clamp = (value: number) => Math.min(1, Math.max(0, value));
    return {
      x: clamp((event.clientX - rect.left) / rect.width),
      y: clamp((event.clientY - rect.top) / rect.height),
    };
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (!interactive || event.button !== 0) return;
    const at = point(event);
    if (!at) return;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    press.current = { ...at, at: performance.now(), id: event.pointerId };
  };
  const onPointerUp = (event: PointerEvent<HTMLDivElement>) => {
    const start = press.current;
    press.current = null;
    if (!start || start.id !== event.pointerId) return;
    const end = point(event);
    if (!end) return;
    flush();
    const held = performance.now() - start.at;
    const moved = Math.hypot(end.x - start.x, end.y - start.y);
    if (moved < TAP_SLOP && held < LONG_PRESS_MS) {
      send({ type: "tap", x: start.x, y: start.y });
      return;
    }
    // A long press is a swipe that does not move.
    const still = moved < TAP_SLOP;
    send({
      type: "swipe",
      from_x: start.x,
      from_y: start.y,
      to_x: still ? start.x : end.x,
      to_y: still ? start.y : end.y,
      duration_ms: Math.round(Math.min(2000, Math.max(still ? 600 : 80, held))),
    });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!interactive || variant === "phone") return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const keys: Partial<Record<string, DeviceKey>> = { Enter: "enter", Backspace: "delete" };
    const key = keys[event.key];
    if (key) {
      event.preventDefault();
      flush();
      send({ type: "key", key });
      return;
    }
    if (event.key.length === 1) {
      event.preventDefault();
      typed.current += event.key;
      if (flushTimer.current) clearTimeout(flushTimer.current);
      flushTimer.current = setTimeout(flush, TYPE_FLUSH_MS);
    }
  };

  // `viewOnlyAndroid` is a fallback: today a running Android device takes
  // input, but a daemon may report one that does not, and Android's words
  // are not the Simulator's.
  const hint = canType
    ? variant === "phone"
      ? t("screen.hintPhone")
      : t("screen.hint")
    : device.platform === "ios"
      ? t("screen.viewOnly")
      : t("screen.viewOnlyAndroid");

  return (
    <div className="q-dev-stage">
      {stream.status === "ended" || stream.status === "error" ? (
        <div className="q-dev-note" role="status">
          <p>
            {stream.ended
              ? endWords((key) => t(key), stream.ended)
              : stream.error
                ? wordsOf(stream.error)
                : t("stream.gone")}
          </p>
          <button type="button" className="q-btn secondary sm" onClick={stream.restart}>
            <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("stream.again")}
          </button>
        </div>
      ) : stream.url ? (
        <div
          className={cn("q-dev-screen", interactive && "live", !live && "stale")}
          aria-busy={!live || undefined}
          tabIndex={interactive ? 0 : -1}
          role="img"
          aria-roledescription={t("screen.role")}
          aria-label={t("screen.label", { name: device.name, hint })}
          onPointerDown={onPointerDown}
          onPointerUp={onPointerUp}
          onPointerCancel={() => {
            press.current = null;
          }}
          onKeyDown={onKeyDown}
          onPaste={(event) => {
            if (!interactive) return;
            const text = event.clipboardData.getData("text/plain");
            if (!text) return;
            event.preventDefault();
            flush();
            send({ type: "text", text });
          }}
          onBlur={flush}
        >
          <img
            ref={imageRef}
            src={stream.url}
            alt=""
            draggable={false}
            onLoad={() => stream.drew(stream.seq)}
          />
        </div>
      ) : (
        <LoadingState label={t("stream.connecting")} className="q-dev-wait" bodyClassName="">
          <Skeleton shape="block" width="100%" height="100%" style={{ borderRadius: 12 }} />
        </LoadingState>
      )}
      <p className="q-dev-hint">{stream.url && !live ? t("stream.connecting") : hint}</p>
    </div>
  );
}

function ToolLine({ status }: { status: DeviceToolStatus }) {
  const { t } = useTranslation("devices");
  const found = status.state === "found";
  return (
    <li className="q-dev-tool">
      <span className={cn("q-dev-tool-gl", found && "ok")} aria-hidden="true">
        {found ? (
          <CheckIcon className="q-icon s14" strokeWidth={1.75} />
        ) : (
          <CircleIcon className="q-icon s14" strokeWidth={1.5} />
        )}
      </span>
      <span className="q-dev-tool-main">
        <span className="q-dev-tool-t">
          {t(`tools.${status.tool}.name`)}
          <span className="q-dev-tool-st">
            {t(
              `tools.state.${found ? "found" : status.state === "unsupported" ? "unsupported" : "missing"}`,
            )}
          </span>
        </span>
        {found ? null : (
          <span className="q-dev-tool-s">
            {t(
              status.state === "unsupported"
                ? `tools.${status.tool}.unsupported`
                : `tools.${status.tool}.install`,
            )}
          </span>
        )}
      </span>
    </li>
  );
}

function Setup({
  view,
  onRefresh,
  title,
  body,
}: {
  view: DevicesView;
  onRefresh: () => void;
  title: string;
  body: string;
}) {
  const { t } = useTranslation("devices");
  return (
    <div className="q-dev-setup">
      <SmartphoneIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
      <h3>{title}</h3>
      <p>{body}</p>
      <ul className="q-dev-tools" aria-label={t("tools.label")}>
        {view.tools.map((status) => (
          <ToolLine key={status.tool} status={status} />
        ))}
      </ul>
      <button type="button" className="q-btn secondary sm" onClick={onRefresh}>
        <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("setup.checkAgain")}
      </button>
    </div>
  );
}

/** The Device tab. */
export function DevicePanel({
  thread,
  variant = "panel",
}: {
  thread: ThreadSummary;
  variant?: Variant;
}) {
  const { t } = useTranslation("devices");
  const client = useFrontClient();
  const enabled = useDevicesEnabled(client);
  const computer = useApp((state) => state.hosts[thread.host]?.name ?? thread.host);
  const state = useDevices(client, enabled === true);
  const labels = useDeviceLabels();
  const [picked, setPicked] = useState<Picked | null>(null);
  const [inputError, setInputError] = useState<ProtoError | null>(null);
  const view = state.view;
  const devices = view?.devices ?? [];
  const { device, lost } = useMemo(() => pickDevice(devices, picked), [devices, picked]);
  // Pin what is shown, so a later listing never moves the view, and follow
  // an AVD to the id it has now.
  useEffect(() => {
    if (!device) return;
    if (picked?.id === device.id && picked.avd === avdOf(device)) return;
    setPicked(pickedOf(device));
  }, [device, picked]);
  // A message about one device's input does not follow the picker.
  // biome-ignore lint/correctness/useExhaustiveDependencies: clears on a new device only.
  useEffect(() => setInputError(null), [device?.id]);
  const pick = (id: string) => {
    const next = devices.find((candidate) => candidate.id === id);
    if (next) setPicked(pickedOf(next));
  };

  const refresh = () => void refreshDevices(client);

  if (enabled === null) {
    return (
      <div className="q-dev">
        <div className="q-dev-setup">
          <h3>{t("unsupported.title")}</h3>
          <p>{t("unsupported.body", { computer })}</p>
        </div>
      </div>
    );
  }
  if (enabled === false) {
    return (
      <div className="q-dev">
        <div className="q-dev-setup">
          <h3>{t("off.title")}</h3>
          <p>{t("off.body", { computer })}</p>
          {variant === "panel" ? (
            <button
              type="button"
              className="q-btn secondary sm"
              onClick={() =>
                navigate({ kind: "placeholder", surface: "settings", path: "/settings/labs" })
              }
            >
              {t("off.open")}
            </button>
          ) : null}
        </div>
      </div>
    );
  }
  if (!view) {
    return (
      <div className="q-dev">
        {state.error ? (
          <div className="q-dev-setup" role="alert">
            <p className="q-danger">{wordsOf(state.error)}</p>
            <button type="button" className="q-btn secondary sm" onClick={refresh}>
              {t("setup.checkAgain")}
            </button>
          </div>
        ) : (
          <LoadingState label={t("loading")} className="q-dev-loading" bodyClassName="">
            <div className="q-dev-bar">
              <Skeleton width={120} height={12} />
            </div>
            <div className="q-dev-stage">
              <Skeleton shape="block" width={220} height={440} style={{ borderRadius: 12 }} />
            </div>
          </LoadingState>
        )}
      </div>
    );
  }

  if (!device && lost && picked) {
    return (
      <div className={cn("q-dev", variant === "phone" && "phone")}>
        <div className="q-dev-bar">
          <Picker devices={devices} current={null} onPick={pick} />
        </div>
        <div className="q-dev-stage">
          <div className="q-dev-note" role="status">
            <p>{t("picker.lost", { name: picked.name })}</p>
          </div>
        </div>
        <Problems view={view} />
      </div>
    );
  }

  if (!device) {
    const none = nothingInstalled(view);
    return (
      <div className="q-dev">
        <Setup
          view={view}
          onRefresh={refresh}
          title={none ? t("setup.title") : t("empty.title")}
          body={none ? t("setup.body", { computer }) : t("empty.body", { computer })}
        />
        <Problems view={view} />
      </div>
    );
  }

  const busy = state.pending.has(device.id);
  const canDrive = view.control;
  // An emulator's serial may be another AVD's until a listing confirms it.
  const confirmed = device.kind !== "emulator" || state.confirmed;
  const drivable = canDrive && device.accepts_input && device.state === "running" && confirmed;
  // Checked again when sent: a connection that just ended blocks it before a re-render.
  const target = (input: DeviceInput) => {
    if (!emulatorConfirmed(client, device)) return;
    void sendDeviceInput(client, device.id, input).then(setInputError);
  };
  const press = (key: DeviceKey) => target({ type: "key", key });
  const stoppable = device.kind !== "physical" && device.state === "running";
  const startable = device.state === "off";

  return (
    <div className={cn("q-dev", variant === "phone" && "phone")}>
      <div className="q-dev-bar">
        <Picker devices={devices} current={device} onPick={pick} />
        {canDrive && (startable || stoppable) ? (
          <button
            type="button"
            className={variant === "phone" ? "q-ibtn" : "q-btn ghost sm"}
            disabled={busy || (stoppable && !confirmed)}
            // The phone's bar is narrow: the device's name keeps the room.
            aria-label={
              variant === "phone" ? (startable ? t("actions.start") : t("actions.stop")) : undefined
            }
            onClick={() => {
              if (startable) void startDevice(client, device.id);
              else if (emulatorConfirmed(client, device)) void stopDevice(client, device.id);
            }}
          >
            <PowerIcon
              className={variant === "phone" ? "q-icon" : "q-icon s14"}
              strokeWidth={1.5}
              aria-hidden
            />
            {variant === "phone" ? null : startable ? t("actions.start") : t("actions.stop")}
          </button>
        ) : null}
        <span className="grow" />
        {canDrive && device.state === "running" && device.accepts_input ? (
          <span className="q-dev-keys">
            <KeyButton
              label={t("keys.back")}
              icon={<ArrowLeftIcon className="q-icon" strokeWidth={1.5} aria-hidden />}
              disabled={!drivable}
              onPress={() => press("back")}
            />
            <KeyButton
              label={t("keys.home")}
              icon={<CircleIcon className="q-icon" strokeWidth={1.5} aria-hidden />}
              disabled={!drivable}
              onPress={() => press("home")}
            />
            <KeyButton
              label={t("keys.recents")}
              icon={<SquareIcon className="q-icon" strokeWidth={1.5} aria-hidden />}
              disabled={!drivable}
              onPress={() => press("recents")}
            />
            {/* Rotating turns auto-rotate off, so rein only rotates emulators. */}
            {device.kind === "physical" ? null : (
              <KeyButton
                label={t("keys.rotate")}
                icon={<RotateCwIcon className="q-icon" strokeWidth={1.5} aria-hidden />}
                disabled={!drivable}
                onPress={() => target({ type: "rotate" })}
              />
            )}
          </span>
        ) : null}
      </div>

      {device.state === "running" && !canDrive ? (
        <div className="q-dev-stage">
          <div className="q-dev-note" role="status">
            <p>{t("noControl")}</p>
          </div>
        </div>
      ) : device.state === "running" ? (
        <Screen
          key={device.id}
          client={client}
          device={device}
          canDrive={canDrive}
          confirmed={confirmed}
          variant={variant}
          onError={setInputError}
        />
      ) : (
        <div className="q-dev-stage">
          <div className="q-dev-note" role="status">
            <p>
              {device.state === "off"
                ? t("off.device", { name: device.name })
                : device.state === "booting"
                  ? t("booting", { name: device.name })
                  : device.state === "unauthorized"
                    ? t("unauthorized")
                    : t("offline")}
            </p>
            {startable && canDrive ? (
              <button
                type="button"
                className="q-btn primary sm"
                disabled={busy}
                onClick={() => void startDevice(client, device.id)}
              >
                {t("actions.start")}
              </button>
            ) : null}
          </div>
        </div>
      )}

      <div className="q-dev-meta">
        <span className="q-dev-meta-t">
          {labels.platform(device)} · {labels.kind(device)}
          {device.state !== "running" ? ` · ${labels.state(device)}` : ""}
        </span>
      </div>
      {inputError || state.error ? (
        <p className="q-dev-err" role="alert">
          {wordsOf((inputError ?? state.error) as ProtoError)}
        </p>
      ) : null}
      <Problems view={view} />
    </div>
  );
}

function Problems({ view }: { view: DevicesView }) {
  const { t } = useTranslation("devices");
  if (view.problems.length === 0) return null;
  return (
    <details className="q-dev-problems">
      <summary>{t("problems", { count: view.problems.length })}</summary>
      <ul>
        {view.problems.map((problem) => (
          <li key={problem} className="q-mono">
            {problem}
          </li>
        ))}
      </ul>
    </details>
  );
}
