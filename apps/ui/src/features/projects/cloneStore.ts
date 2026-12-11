/**
 * Background clones and the rein-managed clone folder.
 *
 * The daemon runs `git clone --progress` as a background job and streams
 * snapshots as transient frames, so a big repository never meets a request
 * timeout and keeps going when the dialog closes or the connection drops. A
 * reconnecting view asks for the current list. While the Add project dialog
 * is not showing a clone, its progress lives in a toast with Cancel, the way
 * T3 Code shows clones.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ProjectClone, ProjectSettings, ProtoError, ResponseBody } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { onProjectCloneFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient, getState, openNewThread } from "@/lib/store/appStore";
import { dismissToast, progressToast, pushToast } from "@/lib/toast";
import { markAdded, pendingAdd } from "../newThread/continueAfterAdd";
import { getProjectsState, rememberProject, shortPath } from "./store";

export type CloneState = {
  /** Every clone the daemon reported, by id, newest snapshot only. */
  clones: Record<string, ProjectClone>;
  /** The clone the Add project dialog is showing, if any. */
  watching: string | null;
  /** Where clones go; null until loaded. */
  settings: ProjectSettings | null;
  settingsLoading: boolean;
  settingsSaving: boolean;
  settingsError: ProtoError | null;
};

const INITIAL: CloneState = {
  clones: {},
  watching: null,
  settings: null,
  settingsLoading: false,
  settingsSaving: false,
  settingsError: null,
};

let state: CloneState = INITIAL;
const listeners = new Set<() => void>();
/** Clones whose ending this view already announced. */
const announced = new Set<string>();
/**
 * Clones started from "Add project…" in the new-thread flow. One that ends
 * while the dialog still shows it continues into the draft (the chooser
 * watches the projects list); one sent to the background offers "Start a
 * thread" in its completion toast instead of opening a draft unasked.
 */
const forNewThread = new Set<string>();

function set(patch: Partial<CloneState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useClones<T>(selector: (value: CloneState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

export function getCloneState(): CloneState {
  return state;
}

/** Resets the module-level store for a unit test. */
export function resetCloneStoreForTests(patch: Partial<CloneState> = {}): void {
  state = { ...INITIAL, ...patch };
  announced.clear();
  forNewThread.clear();
  for (const listener of listeners) listener();
}

async function send(request: ClientRequest): Promise<ResponseBody> {
  return (await getClient().request(request as never)) as unknown as ResponseBody;
}

/** A clone failure in the active language: what happened, then what to do. */
export function cloneErrorText(error: ProtoError): string {
  const words = errorWords(error);
  return joinSentences([words.message, words.hint]);
}

/** The repository's short name: the folder it goes into. */
export function cloneName(clone: Pick<ProjectClone, "path">): string {
  return clone.path.split(/[\\/]/).filter(Boolean).pop() ?? clone.path;
}

/** `1.2 GB`, in the active language's number format. */
export function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 100 ? 0 : 1;
  const number = new Intl.NumberFormat(i18n.language, {
    maximumFractionDigits: digits,
  }).format(value);
  // A non-breaking space keeps "400 MB" on one line in a narrow toast.
  return `${number}\u00a0${units[unit]}`;
}

/**
 * What the clone is doing now, in words: the stage, then amounts. Where no
 * bar shows the whole clone's percent (a toast), `overall` puts it in words.
 */
export function cloneProgressText(clone: ProjectClone, overall = false): string {
  const stalled = clone.stalled;
  const stage =
    stalled && (clone.stage === "connecting" || clone.stage === "counting")
      ? i18n.t("dialogs:addProject.clone.waiting")
      : i18n.t(`dialogs:addProject.clone.stage.${clone.stage}`);
  const parts = [stage];
  // Once the whole clone has a percent the bar shows it; the stage's own
  // percent beside it would read as a contradiction.
  if (overall && clone.percent !== null) {
    parts.push(i18n.t("dialogs:addProject.clone.percent", { percent: clone.percent }));
  } else if (clone.stage_percent !== null && clone.percent === null && !stalled) {
    parts.push(i18n.t("dialogs:addProject.clone.percent", { percent: clone.stage_percent }));
  }
  if (clone.received_bytes !== null) {
    parts.push(
      i18n.t("dialogs:addProject.clone.received", { amount: formatBytes(clone.received_bytes) }),
    );
  }
  if (stalled && clone.stage !== "connecting" && clone.stage !== "counting") {
    parts.push(i18n.t("dialogs:addProject.clone.stalled"));
  } else if (clone.bytes_per_second !== null && clone.bytes_per_second > 0) {
    parts.push(
      i18n.t("dialogs:addProject.clone.speed", { amount: formatBytes(clone.bytes_per_second) }),
    );
  }
  return parts.join(" · ");
}

/** Starts a clone; resolves with its first snapshot or the reason it could not start. */
export async function startClone(input: {
  url: string;
  /** Another folder to clone into; null uses the managed folder. */
  parent: string | null;
  folder: string | null;
}): Promise<{ clone: ProjectClone } | { error: string }> {
  const host = getState().localHostId;
  if (!host) return { error: i18n.t("sidebar:projects.noHost") };
  try {
    const response = await send({
      type: "start_project_clone",
      host,
      url: input.url.trim(),
      parent: input.parent,
      folder: input.folder?.trim() ? input.folder.trim() : null,
      name: null,
    });
    if (response.type !== "project_clone") {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    set({ watching: response.clone.clone_id });
    if (pendingAdd()) forNewThread.add(response.clone.clone_id);
    applyClone(response.clone);
    return { clone: response.clone };
  } catch (error) {
    return { error: cloneErrorText(toProtoError(error)) };
  }
}

/** Stops a clone; the daemon removes its partial folder. */
export async function cancelClone(cloneId: string): Promise<void> {
  const host = getState().localHostId;
  if (!host) return;
  try {
    const response = await send({ type: "cancel_project_clone", host, clone_id: cloneId });
    if (response.type === "project_clone") applyClone(response.clone);
  } catch (error) {
    pushToast({
      title: i18n.t("dialogs:addProject.clone.cancelFailed"),
      description: cloneErrorText(toProtoError(error)),
      variant: "error",
    });
  }
}

/** Reads the clones the daemon is running, after a (re)connect. */
export async function loadClones(): Promise<void> {
  const host = getState().localHostId;
  if (!host) return;
  try {
    const response = await send({ type: "list_project_clones", host });
    if (response.type !== "project_clones") return;
    for (const clone of response.clones) {
      // Ended before this view connected: nothing to announce.
      if (clone.state !== "running" && !state.clones[clone.clone_id]) {
        announced.add(clone.clone_id);
      }
      applyClone(clone);
    }
  } catch {
    // Progress is informational; the next frame or reconnect fills it in.
  }
}

/**
 * The Add project dialog opened or closed. Open, it shows the clone it
 * started, so that clone's toast steps aside; closed, every running clone
 * shows its progress in a toast.
 */
export function cloneDialogShown(open: boolean): void {
  if (open && state.watching) dismissToast(toastId(state.watching));
  if (!open) for (const clone of Object.values(state.clones)) syncToast(clone);
}

/** Forgets an ended clone the dialog was showing (Try again, Close). */
export function forgetClone(cloneId: string): void {
  const { [cloneId]: _gone, ...rest } = state.clones;
  set({ clones: rest, watching: state.watching === cloneId ? null : state.watching });
}

function toastId(cloneId: string): string {
  return `clone\u0000${cloneId}`;
}

function dialogShows(cloneId: string): boolean {
  return state.watching === cloneId && getState().ui.addProjectOpen;
}

/** Shows a running clone's progress in a toast while the dialog is elsewhere. */
function syncToast(clone: ProjectClone): void {
  if (clone.state !== "running" || dialogShows(clone.clone_id)) return;
  progressToast(toastId(clone.clone_id), {
    title: i18n.t("dialogs:addProject.clone.toastTitle", { name: cloneName(clone) }),
    description: cloneProgressText(clone, true),
    action: {
      label: i18n.t("dialogs:addProject.clone.cancel"),
      onClick: () => void cancelClone(clone.clone_id),
    },
  });
}

/** Folds one snapshot in: progress, the finished project, and what to say. */
export function applyClone(clone: ProjectClone): void {
  const previous = state.clones[clone.clone_id];
  // Frames can cross a request's answer; never step back from an ending.
  if (previous && previous.state !== "running" && clone.state === "running") return;
  set({ clones: { ...state.clones, [clone.clone_id]: clone } });
  // A clone for a new thread that ends while the dialog shows it continues
  // into the draft, even when it only reopened the project listed last.
  if (
    clone.state === "done" &&
    clone.project &&
    forNewThread.has(clone.clone_id) &&
    dialogShows(clone.clone_id)
  ) {
    // Clone frames come from the computer in front only (frames.ts).
    markAdded(clone.project, getState().focus);
  }
  if (clone.project) rememberProject(clone.project);
  if (clone.state === "running") {
    syncToast(clone);
    return;
  }
  if (announced.has(clone.clone_id)) return;
  announced.add(clone.clone_id);
  const id = toastId(clone.clone_id);
  const shown = dialogShows(clone.clone_id);
  const startsThread = forNewThread.delete(clone.clone_id);
  if (clone.state === "done" && clone.project) {
    const home = getProjectsState().home;
    const project = clone.project;
    // The dialog closes itself on success; the toast says where it went. A
    // clone meant for a new thread that finished in the background offers
    // to start it rather than opening the draft under whatever is on screen.
    const offer = startsThread && !shown;
    // The clone ran on the computer in front (its frames come from no
    // other): the draft opens there, whatever is in front by the click.
    const machine = getState().focus;
    pushToast({
      title: i18n.t("dialogs:addProject.added", { name: project.name }),
      description: i18n.t(
        clone.reused ? "dialogs:addProject.clone.reusedBody" : "dialogs:addProject.addedBody",
        { path: shortPath(project.path, home) },
      ),
      variant: "success",
      ...(offer
        ? {
            action: {
              label: i18n.t("dialogs:addProject.clone.startThread"),
              onClick: () =>
                openNewThread({
                  host: project.host,
                  workspace: project.path,
                  ...(machine !== null ? { machine } : {}),
                }),
            },
          }
        : {}),
    });
    dismissToast(id);
    return;
  }
  dismissToast(id);
  // The dialog shows a failure in place; a hidden one gets a toast.
  if (clone.state === "failed" && !shown) {
    pushToast({
      title: i18n.t("dialogs:addProject.clone.failed", { name: cloneName(clone) }),
      description: clone.error
        ? cloneErrorText(clone.error)
        : i18n.t("dialogs:addProject.clone.failedBody"),
      variant: "error",
    });
  }
}

onProjectCloneFrame((event) => applyClone(event.clone));

// ---------------------------------------------------------------------------
// The managed folder
// ---------------------------------------------------------------------------

export async function loadProjectSettings(): Promise<void> {
  const host = getState().localHostId;
  if (!host) return;
  set({ settingsLoading: true, settingsError: null });
  try {
    const response = await send({ type: "get_project_settings", host });
    if (response.type !== "project_settings") {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    set({ settings: response.settings, settingsLoading: false });
  } catch (error) {
    set({ settingsLoading: false, settingsError: toProtoError(error) });
  }
}

/** Saves the managed folder; null or empty goes back to `~/rein`. */
export async function saveManagedRoot(root: string | null): Promise<boolean> {
  const host = getState().localHostId;
  if (!host) return false;
  set({ settingsSaving: true, settingsError: null });
  try {
    const response = await send({
      type: "set_project_settings",
      host,
      managed_root: root?.trim() ? root.trim() : null,
    });
    if (response.type !== "project_settings") {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    set({ settings: response.settings, settingsSaving: false });
    return true;
  } catch (error) {
    set({ settingsSaving: false, settingsError: toProtoError(error) });
    return false;
  }
}
