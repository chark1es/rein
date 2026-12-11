/**
 * Background clones and the rein-managed clone folder.
 *
 * The daemon runs `git clone --progress` as a background job and streams
 * snapshots as transient frames, so a big repository never meets a request
 * timeout and keeps going when the dialog closes or the connection drops. A
 * reconnecting view asks for the current list. While the Add project dialog
 * is not showing a clone, its progress lives in a toast with Cancel, the way
 * T3 Code shows clones.
 *
 * Every clone belongs to the computer it was started on (ADR-134), captured
 * when the request is sent: its reply, its progress frames (delivered from
 * every connected computer, frames.ts), the finished project, the list it
 * joins and its toast all name that computer, never whichever is in front.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ProjectClone, ProjectSettings, ProtoError, ResponseBody } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { frameMachine, onProjectCloneFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  frontMachine,
  getState,
  type MachineRef,
  machineRef,
  openNewThread,
  sliceFor,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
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
/** The computer each clone runs on, from its request or its first frame. */
const cloneMachines = new Map<string, MachineKey>();

/**
 * Clone starts whose reply has not come yet, each with what was meant when
 * it was submitted: its computer and whether it continues into a new
 * thread. A daemon can end a clone (a reused checkout) and send that frame
 * before the start's reply names its id; such an ending is held until the
 * replies on that computer say whose it is (ADR-134).
 */
type StartInFlight = {
  machine: MachineKey;
  forNewThread: boolean;
  /** Clones this view already knew when the start was sent: never this one. */
  known: ReadonlySet<string>;
};
const startsInFlight = new Set<StartInFlight>();
/** Endings held for a start's reply, with the computer they came from. */
const heldEndings = new Map<string, MachineKey>();

/** Whether a start still waiting on `machine` could be the one `cloneId` answers. */
function awaitsReply(cloneId: string, machine: MachineKey): boolean {
  for (const start of startsInFlight) {
    if (start.machine === machine && !start.known.has(cloneId)) return true;
  }
  return false;
}

/**
 * A start on `machine` was answered (or refused): its own held ending, if
 * any, is settled with the intent captured at submit; any other held ending
 * no start still waiting could claim is settled as someone else's.
 */
function releaseEndings(machine: MachineKey): void {
  for (const [cloneId, from] of [...heldEndings]) {
    if (from !== machine || awaitsReply(cloneId, machine)) continue;
    heldEndings.delete(cloneId);
    const clone = state.clones[cloneId];
    if (clone) settleClone(clone, machine);
  }
}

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
  cloneMachines.clear();
  startsInFlight.clear();
  heldEndings.clear();
  for (const listener of listeners) listener();
}

async function send(ref: MachineRef, request: ClientRequest): Promise<ResponseBody> {
  return (await ref.client.request(request as never)) as unknown as ResponseBody;
}

/**
 * Captures computer `key` (the one in front when absent) for a request now,
 * with its daemon's own host there.
 */
function target(key?: MachineKey | null): { ref: MachineRef; host: string } | null {
  const ref = machineRef(key);
  if (ref === null) return null;
  const host = sliceFor(ref.machine)?.localHostId ?? null;
  return host ? { ref, host } : null;
}

/** The computer a clone runs on, as far as this view knows. */
export function cloneMachine(cloneId: string): MachineKey | null {
  return cloneMachines.get(cloneId) ?? null;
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

/**
 * Starts a clone on computer `machine` (the Add project dialog's; the one in
 * front when absent); resolves with its first snapshot or the reason it
 * could not start.
 */
export async function startClone(
  input: {
    url: string;
    /** Another folder to clone into; null uses the managed folder. */
    parent: string | null;
    folder: string | null;
  },
  machine?: MachineKey | null,
): Promise<{ clone: ProjectClone } | { error: string }> {
  const on = target(machine);
  if (!on) return { error: i18n.t("sidebar:projects.noHost") };
  const { ref, host } = on;
  // What this start is for is decided now, not when its reply comes.
  const start: StartInFlight = {
    machine: ref.machine,
    forNewThread: pendingAdd() !== null,
    known: new Set(Object.keys(state.clones)),
  };
  startsInFlight.add(start);
  try {
    const response = await send(ref, {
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
    const id = response.clone.clone_id;
    startsInFlight.delete(start);
    cloneMachines.set(id, ref.machine);
    // The dialog shows the clone only while it is still on the computer the
    // clone runs on; one that moved on hears of it in a toast instead.
    if (frontMachine() === ref.machine) set({ watching: id });
    if (start.forNewThread) forNewThread.add(id);
    applyClone(response.clone, ref.machine);
    releaseEndings(ref.machine);
    return { clone: response.clone };
  } catch (error) {
    startsInFlight.delete(start);
    releaseEndings(ref.machine);
    return { error: cloneErrorText(toProtoError(error)) };
  }
}

/** Stops a clone; the daemon removes its partial folder. */
export async function cancelClone(cloneId: string): Promise<void> {
  const on = target(cloneMachines.get(cloneId));
  if (!on) return;
  const { ref, host } = on;
  try {
    const response = await send(ref, { type: "cancel_project_clone", host, clone_id: cloneId });
    if (response.type === "project_clone") applyClone(response.clone, ref.machine);
  } catch (error) {
    pushToast({
      title: i18n.t("dialogs:addProject.clone.cancelFailed"),
      description: cloneErrorText(toProtoError(error)),
      variant: "error",
    });
  }
}

/** Reads the clones computer `machine`'s daemon is running, after a (re)connect. */
export async function loadClones(machine?: MachineKey | null): Promise<void> {
  const on = target(machine);
  if (!on) return;
  const { ref, host } = on;
  try {
    const response = await send(ref, { type: "list_project_clones", host });
    if (response.type !== "project_clones") return;
    for (const clone of response.clones) {
      // Ended before this view connected: nothing to announce.
      if (clone.state !== "running" && !state.clones[clone.clone_id]) {
        announced.add(clone.clone_id);
      }
      applyClone(clone, ref.machine);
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

/**
 * Folds one snapshot in: progress, the finished project, and what to say.
 * `from` is the computer it came from (a reply's or a frame's); absent, the
 * one the clone was started on.
 */
export function applyClone(clone: ProjectClone, from?: MachineKey): void {
  const machine = from ?? cloneMachines.get(clone.clone_id) ?? frontMachine();
  cloneMachines.set(clone.clone_id, machine);
  const previous = state.clones[clone.clone_id];
  // Frames can cross a request's answer; never step back from an ending.
  if (previous && previous.state !== "running" && clone.state === "running") return;
  set({ clones: { ...state.clones, [clone.clone_id]: clone } });
  // An ending that may answer a start still waiting for its reply: the
  // project joins the list now; what to say waits for the reply.
  if (
    clone.state !== "running" &&
    (heldEndings.has(clone.clone_id) || awaitsReply(clone.clone_id, machine))
  ) {
    heldEndings.set(clone.clone_id, machine);
    if (clone.project) rememberProject(clone.project, machine);
    return;
  }
  settleClone(clone, machine);
}

/** What one snapshot means once this view knows whose clone it is. */
function settleClone(clone: ProjectClone, machine: MachineKey): void {
  // A clone for a new thread that ends while the dialog shows it continues
  // into the draft, even when it only reopened the project listed last.
  if (
    clone.state === "done" &&
    clone.project &&
    forNewThread.has(clone.clone_id) &&
    dialogShows(clone.clone_id)
  ) {
    markAdded(clone.project, machine);
  }
  if (clone.project) rememberProject(clone.project, machine);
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
    const home = getProjectsState().byMachine[machine]?.home ?? null;
    const project = clone.project;
    // The dialog closes itself on success; the toast says where it went. A
    // clone meant for a new thread that finished in the background offers
    // to start it rather than opening the draft under whatever is on screen.
    const offer = startsThread && !shown;
    // The draft opens on the computer the clone ran on, whatever is in
    // front by the click.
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
                openNewThread({ host: project.host, workspace: project.path, machine }),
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

// Frames come from every connected computer, each naming its own; one from
// a computer no longer connected is dropped.
onProjectCloneFrame((event, source) => {
  const machine = frameMachine(source, frontMachine());
  if (machine !== null) applyClone(event.clone, machine);
});

// ---------------------------------------------------------------------------
// The managed folder
// ---------------------------------------------------------------------------

export async function loadProjectSettings(machine?: MachineKey | null): Promise<void> {
  const on = target(machine);
  if (!on) return;
  const { ref, host } = on;
  // A slower answer for a computer the dialog has since left shows nowhere.
  const read = ++settingsReads;
  set({ settingsLoading: true, settingsError: null });
  try {
    const response = await send(ref, { type: "get_project_settings", host });
    if (read !== settingsReads) return;
    if (response.type !== "project_settings") {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    set({ settings: response.settings, settingsLoading: false });
  } catch (error) {
    if (read !== settingsReads) return;
    set({ settingsLoading: false, settingsError: toProtoError(error) });
  }
}

/** Settings reads so far; only the latest one's answer is shown. */
let settingsReads = 0;

/** Saves the managed folder; null or empty goes back to `~/rein`. */
export async function saveManagedRoot(
  root: string | null,
  machine?: MachineKey | null,
): Promise<boolean> {
  const on = target(machine);
  if (!on) return false;
  const { ref, host } = on;
  set({ settingsSaving: true, settingsError: null });
  try {
    const response = await send(ref, {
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
