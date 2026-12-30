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
 * Its end is handled here, once, whatever is mounted: the project joins its
 * computer's list, and a clone this view started gets its toast, with
 * "Start a thread" when it was started for one. The Add project dialog
 * shows only the clone it started itself while it stays open on that
 * computer; closing it or choosing another computer detaches the clone, and
 * no later dialog takes it up again. Frames sent
 * while a computer was away are lost, so each (re)connect of a computer
 * this view follows clones on reads its list again: a clone that ended
 * meanwhile ends here once, and one it no longer has is dropped. A start
 * whose reply never came (the connection dropped after it was sent) is
 * settled by that computer's next list: each start sends a random submission
 * id, the daemon echoes it on the clone, and the start takes only the clone
 * carrying its id, once. A daemon that echoes no id (an older one) is never
 * guessed at.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ProjectClone, ProjectSettings, ProtoError, ResponseBody } from "@/gen";
import { neverDispatched, outcomeUnknown } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { frameMachine, onProjectCloneFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  store as appStore,
  connectedMachines,
  frontMachine,
  getState,
  type MachineRef,
  machineRef,
  newStartId,
  onMachineReady,
  openNewThread,
  sliceFor,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { dismissToast, progressToast, pushToast } from "@/lib/toast";
import { markAdded, pendingAdd } from "../newThread/continueAfterAdd";
import { getProjectsState, rememberProject, shortPath } from "./store";

export type CloneState = {
  /**
   * Clones by id, newest snapshot only: the running ones this view follows
   * (`mine`) and every ending heard.
   */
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

/**
 * Clones this view started (or found running after a reconnect) and has not
 * announced the end of yet, with what was meant when they were submitted:
 * their computer, and whether the clone continues into a new thread. Only
 * these get toasts. Ending frames for any other clone only add its project
 * to its computer's list; one that ends before its start's reply names it is
 * announced when the reply does.
 */
const mine = new Map<string, { machine: MachineKey; forNewThread: boolean }>();

/**
 * Clones of this view whose end was handled (announced, or dropped with
 * their computer), kept apart from `mine`: a later list or frame that still
 * shows one running never takes it up or announces it again.
 */
const finished = new Set<string>();

/**
 * Starts sent whose reply never came: the connection dropped, or the request
 * timed out, after it was written, so the daemon may have taken it (ADR-134
 * rule 2). By computer; each knows, before it is sent, the random submission
 * id it sends, which the daemon keeps with the clone and echoes in its list.
 * That computer's next list settles each once: with the clone that carries
 * its id (running or ended), which the start then follows as if its reply had
 * named it, or with null. Never with a clone that carries another id or none,
 * whatever its repository: that is another device's, or an older daemon's.
 */
const unanswered = new Map<
  MachineKey,
  Array<{ submission: string; settle: (clone: ProjectClone | null) => void }>
>();

/** Whether this view already knows clone `id` has ended. */
function ended(id: string): boolean {
  const known = state.clones[id];
  return finished.has(id) || (known !== undefined && known.state !== "running");
}

/**
 * The open Add project dialog, one number per opening (ADR-134). A start
 * whose reply comes after the dialog it was sent from closed is not shown in
 * any dialog.
 */
let dialog: { open: boolean; session: number } = { open: false, session: 0 };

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
  mine.clear();
  finished.clear();
  unanswered.clear();
  dialog = { open: false, session: 0 };
  seen = null;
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
  const intent = { machine: ref.machine, forNewThread: pendingAdd() !== null };
  const from = dialog.session;
  const submission = newStartId();
  let clone: ProjectClone;
  try {
    const response = await send(ref, {
      type: "start_project_clone",
      host,
      url: input.url.trim(),
      parent: input.parent,
      folder: input.folder?.trim() ? input.folder.trim() : null,
      name: null,
      submission_id: submission,
    });
    if (response.type !== "project_clone") {
      // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    clone = response.clone;
  } catch (error) {
    const proto = toProtoError(error);
    // A daemon's refusal, or a request that never left: it did not start.
    if (!outcomeUnknown(error) || neverDispatched(error)) return { error: cloneErrorText(proto) };
    // Sent, but no reply: the daemon may be cloning. The dialog keeps
    // showing the start (interrupted while its computer is away) until that
    // computer's list says.
    const taken = await new Promise<ProjectClone | null>((settle) => {
      unanswered.set(ref.machine, [...(unanswered.get(ref.machine) ?? []), { submission, settle }]);
      void loadClones(ref.machine);
    });
    if (taken === null) {
      return {
        error: joinSentences([
          i18n.t("dialogs:addProject.clone.unconfirmed"),
          cloneErrorText(proto),
        ]),
      };
    }
    clone = taken;
  }
  const id = clone.clone_id;
  if (!finished.has(id)) mine.set(id, intent);
  // Only the dialog it was started from shows it, while that stays open on
  // the clone's computer.
  if (dialog.open && dialog.session === from && frontMachine() === ref.machine) {
    set({ watching: id });
  }
  applyClone(clone, ref.machine);
  return { clone };
}

/** Stops a clone. The final frame says if any files were kept. */
export async function cancelClone(cloneId: string): Promise<void> {
  const own = mine.get(cloneId);
  const on = own ? target(own.machine) : null;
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

/**
 * Reads the clones computer `machine`'s daemon has, after a (re)connect. One
 * this view followed there that the list no longer has ended unheard (its
 * daemon restarted): it is dropped. A start there that never had its reply
 * takes the clone that carries its submission id, once; with none, it did
 * not start, or its daemon echoes no id (a project it added is listed).
 */
export async function loadClones(machine?: MachineKey | null): Promise<void> {
  const on = target(machine);
  if (!on) return;
  const { ref, host } = on;
  // Only clones followed when the list was asked: a start answered since
  // may not be in it yet.
  const asked = [...mine].filter(([, own]) => own.machine === ref.machine).map(([id]) => id);
  const waiting = unanswered.get(ref.machine) ?? [];
  try {
    const response = await send(ref, { type: "list_project_clones", host });
    if (response.type !== "project_clones") return;
    const listed = new Set(response.clones.map((clone) => clone.clone_id));
    dropClones(asked.filter((id) => !listed.has(id) && mine.has(id)));
    // Each start waiting there is settled once, by the first list that
    // answers; the clone it takes is its own to follow, not this list's.
    const taken = new Map<string, ProjectClone>();
    const still = unanswered.get(ref.machine) ?? [];
    const settled = waiting.filter((start) => still.includes(start));
    const left = still.filter((start) => !settled.includes(start));
    if (left.length > 0) unanswered.set(ref.machine, left);
    else unanswered.delete(ref.machine);
    const claims: Array<[(clone: ProjectClone | null) => void, ProjectClone | null]> = [];
    for (const start of settled) {
      const clone =
        response.clones.find(
          (entry) =>
            entry.submission_id === start.submission &&
            !mine.has(entry.clone_id) &&
            !finished.has(entry.clone_id),
        ) ?? null;
      if (clone) taken.set(clone.clone_id, clone);
      claims.push([start.settle, clone]);
    }
    for (const clone of response.clones) {
      if (taken.has(clone.clone_id)) continue;
      // One still running is followed here (ended before this view
      // connected: nothing to announce). A list read before an end this
      // view already heard never brings the clone back.
      if (clone.state === "running" && !mine.has(clone.clone_id) && !ended(clone.clone_id)) {
        mine.set(clone.clone_id, { machine: ref.machine, forNewThread: false });
      }
      applyClone(clone, ref.machine, true);
    }
    for (const [settle, clone] of claims) settle(clone);
  } catch {
    // Progress is informational; the next frame or reconnect fills it in.
  }
}

/**
 * The Add project dialog opened or closed (ADR-134). Each opening starts
 * with no clone shown; closing detaches the one it showed.
 */
export function cloneDialogShown(open: boolean): void {
  if (open === dialog.open) return;
  dialog = { open, session: dialog.session + 1 };
  if (!open) release();
}

/**
 * The open dialog moved to another computer (ADR-134 rule 4): the clone it
 * shows, and one whose start has not answered yet, go on without it.
 */
export function detachClone(): void {
  dialog = { ...dialog, session: dialog.session + 1 };
  release();
}

/** No clone is shown: every running clone of this view shows its progress in a toast, and ends in one. */
function release(): void {
  if (state.watching !== null) set({ watching: null });
  for (const clone of Object.values(state.clones)) syncToast(clone);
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
  if (clone.state !== "running" || !mine.has(clone.clone_id) || dialogShows(clone.clone_id)) {
    return;
  }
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
 * Folds one snapshot from computer `from` in: progress, the finished
 * project, and what to say. `listed`: the snapshot came from a clone list,
 * which keeps ended clones for a while (the daemon's `KEEP_ENDED`), so an
 * ended clone this view does not follow there may be history whose project
 * was removed since: it never puts that project back. The computer's own
 * project list, read on every (re)connect, says which projects it has.
 */
export function applyClone(clone: ProjectClone, from: MachineKey, listed = false): void {
  const previous = state.clones[clone.clone_id];
  // Frames can cross a request's answer; never step back from an ending.
  const current = previous && previous.state !== "running" ? previous : clone;
  const own = mine.get(current.clone_id);
  // A running clone is kept only while this view follows it.
  if (current !== previous && (own || current.state !== "running")) {
    set({ clones: { ...state.clones, [clone.clone_id]: current } });
  }
  // The project joins its computer's list whoever started the clone, as its
  // end is heard; a list's old ending of someone else's clone does not.
  if (current.project && (own || !listed)) rememberProject(current.project, from);
  if (!own) return;
  if (current.state === "running") {
    syncToast(current);
    return;
  }
  mine.delete(current.clone_id);
  finished.add(current.clone_id);
  const id = toastId(current.clone_id);
  dismissToast(id);
  const shown = dialogShows(current.clone_id);
  if (current.state === "done" && current.project) {
    const project = current.project;
    // A clone for a new thread that ends while the dialog shows it continues
    // into the draft, even when it only reopened the project listed last.
    if (own.forNewThread && shown) markAdded(project, own.machine);
    const home = getProjectsState().byMachine[own.machine]?.home ?? null;
    // The dialog closes itself on success; the toast says where it went. A
    // clone meant for a new thread that finished in the background offers
    // to start it rather than opening the draft under whatever is on screen;
    // the draft opens on the computer the clone ran on.
    const offer = own.forNewThread && !shown;
    pushToast({
      title: i18n.t("dialogs:addProject.added", { name: project.name }),
      description: i18n.t(
        current.reused ? "dialogs:addProject.clone.reusedBody" : "dialogs:addProject.addedBody",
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
                  machine: own.machine,
                }),
            },
          }
        : {}),
    });
    return;
  }
  // The dialog closes on cancellation. A partial checkout can contain
  // work the daemon cannot safely remove, even when Git already has HEAD.
  if (current.state === "cancelled" && current.error) {
    pushToast({
      title: i18n.t("dialogs:addProject.clone.cancelKept"),
      description: i18n.t("dialogs:addProject.clone.cancelKeptBody", { path: current.path }),
      variant: "info",
    });
    return;
  }
  // The dialog shows a failure in place; a hidden one gets a toast.
  if (current.state === "failed" && !shown) {
    pushToast({
      title: i18n.t("dialogs:addProject.clone.failed", { name: cloneName(current) }),
      description: current.error
        ? cloneErrorText(current.error)
        : i18n.t("dialogs:addProject.clone.failedBody"),
      variant: "error",
    });
  }
}

/** The computers last looked at by `followComputers`. */
let seen: { focus: unknown; elsewhere: unknown } | null = null;

/**
 * Keeps this view's clones with their computers (ADR-134). One that is no
 * longer connected takes its clones with it: the dialog stops showing one
 * and its toast goes, rather than waiting for an end that will never be
 * heard.
 */
function followComputers(): void {
  if (mine.size === 0) return;
  const app = getState();
  if (seen?.focus === app.focus && seen.elsewhere === app.elsewhere) return;
  seen = { focus: app.focus, elsewhere: app.elsewhere };
  const connected = new Set(connectedMachines(app));
  dropClones([...mine].filter(([, own]) => !connected.has(own.machine)).map(([id]) => id));
}

/** Stops following clones whose end will never be heard: out of the list, the dialog and the toasts. */
function dropClones(ids: string[]): void {
  if (ids.length === 0) return;
  const clones = { ...state.clones };
  for (const id of ids) {
    mine.delete(id);
    finished.add(id);
    delete clones[id];
    dismissToast(toastId(id));
  }
  set({ clones, watching: ids.includes(state.watching ?? "") ? null : state.watching });
}

try {
  appStore.subscribe(followComputers);
} catch {
  // A test that replaces the app store has no computers to follow.
}
try {
  // Each handshake of the computer in front, or of one this view follows
  // clones on, reads its list again, whatever dialog is open (ADR-134).
  onMachineReady((key) => {
    const follows = unanswered.has(key) || [...mine.values()].some((own) => own.machine === key);
    if (follows || key === frontMachine()) void loadClones(key);
  });
} catch {
  // A test that replaces the app store has no handshakes to hear.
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
