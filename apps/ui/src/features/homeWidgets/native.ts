/**
 * Hands the widgets to the phone (ADR-260).
 *
 * The native widget runs outside the app, so it draws a copy the shell
 * stores: an App Group on iOS, the app's private files on Android. The copy
 * is only as new as the last time rein ran, and each widget says when its
 * content changed.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import type { HomeWidget } from "@/gen";
import { i18n } from "@/lib/i18n";
import { deviceAlertsPlatform } from "@/lib/platform/push";
import { tauriInternals } from "@/lib/platform/tauri";
import { getState, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey, machineIdOf, scopedThreadId } from "@/lib/store/machines";
import {
  followHomeWidgets,
  getHomeWidgets,
  type HomeWidgetsState,
  onHomeWidgetsChange,
  seedHomeWidgets,
} from "./store";

const SAVED_KEY = "rein.homeWidgets";
/**
 * How long what a computer said is kept without hearing from it. A computer
 * removed on another device while this app was closed goes no later than this.
 */
const KEEP_MS = 30 * 24 * 60 * 60_000;
/** Coalesces an agent's burst of changes into one write. */
const SYNC_DELAY_MS = 1_000;

export type NativeHomeWidget = {
  id: string;
  title: string;
  value?: string;
  detail?: string;
  progress?: number;
  rows: { label: string; value: string }[];
  /** Opens the thread that keeps the widget: the same link an alert uses. */
  url: string;
  /** When the content changed, in milliseconds since the epoch. */
  at: number;
};

/** The shape both phones decode (`HomeWidgets` in Swift and Kotlin); keep in step. */
export type NativeHomeWidgets = {
  v: 1;
  widgets: NativeHomeWidget[];
  /** The iPhone's words; Android has its own string resources. */
  words: { choose: string; gone: string };
};

/** The link to a widget's thread, built here so an agent never supplies one. */
function threadUrl(machine: MachineKey, thread: string, several: boolean): string {
  const id = machineIdOf(machine);
  if (id !== null) return `rein://thread/${encodeURIComponent(id)}/${encodeURIComponent(thread)}`;
  // This device's own way in has no id on the account; its thread is scoped
  // only while another computer could be in front, as the agents widget does.
  const own = machine === LOCAL_MACHINE && !several ? thread : scopedThreadId(machine, thread);
  return `rein://thread/${encodeURIComponent(own)}`;
}

function nativeWidget(machine: MachineKey, widget: HomeWidget, several: boolean): NativeHomeWidget {
  return {
    id: widget.id,
    title: widget.title,
    ...(widget.value ? { value: widget.value } : {}),
    ...(widget.detail ? { detail: widget.detail } : {}),
    ...(widget.progress == null ? {} : { progress: widget.progress }),
    rows: widget.rows.map(({ label, value }) => ({ label, value })),
    url: threadUrl(machine, widget.thread_id, several),
    at: Date.parse(widget.updated_at),
  };
}

export function buildNativeWidgets(
  heard: HomeWidgetsState,
  several: boolean,
  t: (key: string) => string = (key) => String(i18n.t(key as never)),
): NativeHomeWidgets {
  return {
    v: 1,
    // By computer key, so the list does not reorder as computers answer.
    widgets: Object.keys(heard)
      .sort()
      .flatMap((key) =>
        (heard[key]?.widgets ?? []).map((widget) => nativeWidget(key, widget, several)),
      ),
    words: { choose: t("shell:homeWidget.choose"), gone: t("shell:homeWidget.gone") },
  };
}

/** Whether this phone build can draw the widgets. False off the phone and in an older shell. */
export async function homeWidgetsAvailable(): Promise<boolean> {
  const shell = tauriInternals();
  if (!shell || deviceAlertsPlatform() === null) return false;
  try {
    const status = await shell.invoke<{ available?: boolean }>("home_widgets_status");
    return status?.available === true;
  } catch {
    return false;
  }
}

/** What an earlier run heard, without what is too old or not readable. */
export function readSavedWidgets(now: number = Date.now()): HomeWidgetsState {
  try {
    const saved: unknown = JSON.parse(window.localStorage.getItem(SAVED_KEY) ?? "{}");
    if (typeof saved !== "object" || saved === null) return {};
    return Object.fromEntries(
      Object.entries(saved as Record<string, Partial<HomeWidgetsState[string]>>).filter(
        ([, entry]) =>
          Array.isArray(entry?.widgets) &&
          typeof entry.heardAt === "number" &&
          now - entry.heardAt < KEEP_MS,
      ),
    ) as HomeWidgetsState;
  } catch {
    return {};
  }
}

function save(heard: HomeWidgetsState): void {
  try {
    if (Object.keys(heard).length === 0) window.localStorage.removeItem(SAVED_KEY);
    else window.localStorage.setItem(SAVED_KEY, JSON.stringify(heard));
  } catch {
    // Without storage a sleeping computer's widgets last for this run only.
  }
}

let started = false;

/** Keeps the phone's copy in step. Inert off the phone and in demo mode (ADR-069). */
export function startHomeWidgets(): void {
  if (started || deviceAlertsPlatform() === null || isDemoMode()) return;
  const shell = tauriInternals();
  if (!shell) return;
  started = true;
  void homeWidgetsAvailable().then((available) => {
    if (!available) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let lastSent = "";
    let warned = false;
    const send = () => {
      timer = null;
      const several = Object.keys(getState().elsewhere).length > 0;
      const snapshot = buildNativeWidgets(getHomeWidgets(), several);
      const key = JSON.stringify(snapshot);
      if (key === lastSent) return;
      lastSent = key;
      void shell.invoke("home_widgets_sync", { snapshot }).catch((error: unknown) => {
        // The next change tries again; the phone keeps its last copy.
        lastSent = "";
        if (warned) return;
        warned = true;
        console.warn("rein: the phone widgets were not written", error);
      });
    };
    const schedule = () => {
      if (timer === null) timer = setTimeout(send, SYNC_DELAY_MS);
    };
    // Nothing is written before something is known: an empty copy then would
    // say that placed widgets were removed.
    onHomeWidgetsChange(() => {
      save(getHomeWidgets());
      schedule();
    });
    let several = Object.keys(getState().elsewhere).length > 0;
    store.subscribe(() => {
      const now = Object.keys(getState().elsewhere).length > 0;
      if (now === several) return;
      several = now;
      if (Object.keys(getHomeWidgets()).length > 0) schedule();
    });
    i18n.on("languageChanged", () => {
      if (Object.keys(getHomeWidgets()).length > 0) schedule();
    });
    seedHomeWidgets(readSavedWidgets());
    followHomeWidgets();
  });
}
