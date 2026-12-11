/**
 * Discovery and import of conversations Claude Code and Codex already saved.
 *
 * The daemon scans real transcripts; this store only shows what it found and
 * relays the person's selection. Progress arrives as transient frames, so a
 * run keeps going if the dialog is closed.
 *
 * A run's end is handled here, once, for every connected computer (ADR-134):
 * it refreshes that computer's projects, and a run started here whose
 * result no import pane shows right now ends in a toast. The dialog shows only the run it
 * started itself, on its own computer: closing it, or a scan of another
 * computer, detaches the run, and no later dialog takes it up again. Frames
 * sent while a computer was away are lost, so each (re)connect of a computer
 * with a run this view follows reads that run again: one that ended
 * meanwhile ends here once, and one its daemon no longer has is dropped.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ImportProgress, ImportScan, ProtoError, ResponseBody } from "@/gen";
import { clientProto, errorWords, toProtoError } from "@/lib/client/errors";
import { frameMachine, onImportFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  frontMachine,
  getState,
  type MachineRef,
  machineRef,
  onMachineReady,
  pushToast,
  sliceFor,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { loadProjects } from "./store";

export type ImportState = {
  scan: ImportScan | null;
  loading: boolean;
  /** Why the scan failed; `importErrorText` words it in the active language. */
  error: ProtoError | null;
  /** Keys the person checked. */
  selected: string[];
  /** Whether every found project is listed, not only the recommended ones. */
  reviewAll: boolean;
  /**
   * The run this dialog started, while the dialog owns it (open, on its
   * computer). Its result is shown only while an import pane is on screen.
   */
  progress: ImportProgress | null;
  /** A start that the daemon refused. */
  starting: boolean;
  /**
   * The computer the scan, selection and progress above are (ADR-134): the
   * Add project dialog's, captured when its scan starts. Every request goes
   * to it; a scan of another computer replaces all of it, never mixes with
   * it.
   */
  machine: MachineKey | null;
};

let state: ImportState = {
  machine: null,
  scan: null,
  loading: false,
  error: null,
  selected: [],
  reviewAll: false,
  progress: null,
  starting: false,
};

const listeners = new Set<() => void>();

/**
 * The latest scan asked. An answer to an earlier one (the dialog moved to
 * another computer, or asked again) is dropped, like a folder listing in
 * `useFolderBrowser`.
 */
let scanRequest = 0;

/**
 * The dialog showing the import, on one computer (ADR-134). It changes when
 * the dialog closes or scans another computer; a run started under an
 * earlier one is no longer shown, and ends in a toast.
 */
let session = 0;

/**
 * Runs this view started that have not ended yet, by import id, with their
 * computer; only these end in a toast.
 */
const mine = new Map<string, MachineKey>();
/**
 * Runs whose end was handled (their computer's projects refreshed once), by
 * import id. The daemon can send a run's end before the reply to its start,
 * which then still says "starting": the reply takes the end from here.
 */
const ends = new Map<string, ImportProgress>();

/**
 * Import panes on screen, by computer. The dialog can own a run (`progress`)
 * while another of its modes is showing; the run's result is visible only
 * while a pane is mounted, otherwise its end is a toast.
 */
const panes = new Map<MachineKey, number>();

/**
 * An import pane for computer `machine` is on screen; the returned function
 * says it left (ImportPanel's effect).
 */
export function showImportPane(machine: MachineKey): () => void {
  panes.set(machine, (panes.get(machine) ?? 0) + 1);
  return () => {
    const left = (panes.get(machine) ?? 1) - 1;
    if (left > 0) panes.set(machine, left);
    else panes.delete(machine);
  };
}

/**
 * Captures computer `key` (the one in front when absent) for an import
 * request, with its daemon's own host there.
 */
function importTarget(
  key: MachineKey | null | undefined,
): { ref: MachineRef; host: string } | null {
  const ref = machineRef(key);
  if (ref === null) return null;
  const host = sliceFor(ref.machine)?.localHostId ?? getState().localHostId;
  return host ? { ref, host } : null;
}

function set(patch: Partial<ImportState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useImportState<T>(selector: (value: ImportState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

export function getImportState(): ImportState {
  return state;
}

/** Resets the module-level store for a unit test. */
export function resetImportStoreForTests(patch: Partial<ImportState> = {}): void {
  state = {
    machine: null,
    scan: null,
    loading: false,
    error: null,
    selected: [],
    reviewAll: false,
    progress: null,
    starting: false,
    ...patch,
  };
  mine.clear();
  ends.clear();
  panes.clear();
  scanRequest = 0;
  session = 0;
  for (const listener of listeners) listener();
}

/** Projects that are shown for the current review mode. */
export function visibleProjects(scan: ImportScan | null, reviewAll: boolean) {
  if (!scan) return [];
  return reviewAll ? scan.projects : scan.projects.filter((project) => project.recommended);
}

/** A scan or import failure in the active language: what happened, then what to do. */
export function importErrorText(error: ProtoError): string {
  const words = errorWords(error);
  return joinSentences([words.message, words.hint]);
}

/**
 * Loads computer `machine`'s scan (the one in front when absent) and checks
 * the projects its daemon recommends. Moving to another computer clears the
 * previous one's scan, selection and progress first; an answer to a scan a
 * later one superseded is dropped.
 */
export async function loadImportScan(machine?: MachineKey | null): Promise<void> {
  const request = ++scanRequest;
  const target = importTarget(machine);
  const key = target?.ref.machine ?? machine ?? frontMachine();
  if (key !== state.machine) {
    session += 1;
    set({ machine: key, scan: null, selected: [], progress: null, starting: false, error: null });
  }
  if (!target) {
    set({ loading: false, error: clientProto("unsupported", "noHost") });
    return;
  }
  const { ref, host } = target;
  const current = () => request === scanRequest && state.machine === ref.machine;
  set({ loading: true, error: null });
  try {
    const response = (await ref.client.request({
      type: "scan_session_imports",
      host,
    } as ClientRequest)) as ResponseBody;
    if (!current()) return;
    if (response.type !== "session_imports") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    const recommended = response.scan.projects
      .filter((project) => project.recommended && project.importable > 0)
      .map((project) => project.key);
    const known = new Set(state.selected);
    set({
      scan: response.scan,
      loading: false,
      error: null,
      selected: state.reviewAll
        ? response.scan.projects
            .filter((project) => known.has(project.key) && project.importable > 0)
            .map((project) => project.key)
        : recommended,
    });
  } catch (error) {
    if (!current()) return;
    const proto = toProtoError(error);
    set({
      loading: false,
      error: proto,
    });
  }
}

/**
 * The dialog closed: the run it shows goes on without it and ends in a
 * toast (ADR-134). The scan stays, as a cache for the next look.
 */
export function detachImport(): void {
  session += 1;
  if (state.progress !== null || state.starting) set({ progress: null, starting: false });
}

export function setReviewAll(reviewAll: boolean): void {
  const shown = visibleProjects(state.scan, reviewAll).map((project) => project.key);
  const selected = reviewAll ? state.selected : state.selected.filter((key) => shown.includes(key));
  set({ reviewAll, selected });
}

export function toggleImportProject(key: string): void {
  const selected = state.selected.includes(key)
    ? state.selected.filter((entry) => entry !== key)
    : [...state.selected, key];
  set({ selected: selected.filter((entry) => shownKeys().includes(entry)) });
}

export function selectAllImportProjects(): void {
  set({ selected: shownKeys().filter((key) => importableByKey(key) > 0) });
}

export function selectNoImportProjects(): void {
  set({ selected: [] });
}

function shownKeys(): string[] {
  return visibleProjects(state.scan, state.reviewAll).map((project) => project.key);
}

function importableByKey(key: string): number {
  return state.scan?.projects.find((project) => project.key === key)?.importable ?? 0;
}

/**
 * Starts importing the checked projects on the computer whose scan is shown
 * (the selection is that computer's). The dialog shows the run while it is
 * the same dialog on the same computer; otherwise its end is a toast.
 */
export async function startImport(): Promise<void> {
  const target = state.machine === null ? null : importTarget(state.machine);
  if (!target) {
    pushToast({
      title: i18n.t("shell:projectImport.startFailed"),
      description: i18n.t("shell:errors.noHost.message"),
      variant: "error",
    });
    return;
  }
  if (state.selected.length === 0) {
    pushToast({
      title: i18n.t("shell:projectImport.chooseFirst"),
      description: i18n.t("shell:projectImport.checkOne"),
      variant: "info",
    });
    return;
  }
  const { ref, host } = target;
  const own = session;
  set({ starting: true });
  try {
    const response = (await ref.client.request({
      type: "import_sessions",
      host,
      projects: state.selected,
    } as ClientRequest)) as ResponseBody;
    if (response.type !== "session_import_status" || !response.progress) {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    const progress = ends.get(response.progress.import_id) ?? response.progress;
    if (own === session) set({ progress, starting: false });
    mine.set(progress.import_id, ref.machine);
    if (!progress.running) applyImportEvent(progress, ref.machine);
  } catch (error) {
    if (own === session) set({ starting: false });
    pushToast({
      title: i18n.t("shell:projectImport.startFailed"),
      description: importErrorText(toProtoError(error)),
      variant: "error",
    });
  }
}

/**
 * Applies one progress snapshot from computer `from`. The dialog follows it
 * only when it is the run it started (`owned`); any run's end refreshes
 * `from`'s projects, and one started here whose result no pane shows right
 * now (the dialog closed, or shows another mode) says how it went in a
 * toast.
 */
export function applyImportEvent(progress: ImportProgress, from: MachineKey): void {
  const owned = state.machine === from && state.progress?.import_id === progress.import_id;
  if (owned) set({ progress });
  if (progress.running) return;
  if (!ends.has(progress.import_id)) {
    ends.set(progress.import_id, progress);
    // The imported threads arrived as ordinary journal events; register the
    // newly added projects, once per run. A list asked before the import
    // ended would miss them: this one supersedes it.
    void loadProjects(from, { force: true });
  }
  if (!mine.delete(progress.import_id)) return;
  if (owned && panes.has(from)) {
    void loadImportScan(from);
    return;
  }
  // Said in the toast; a pane shown later reads its scan afresh.
  if (owned) set({ progress: null });
  pushToast({
    title:
      progress.imported > 0
        ? i18n.t("dialogs:import.imported", { count: progress.imported })
        : i18n.t("dialogs:import.nothingNew"),
    ...(progress.failed > 0
      ? { description: i18n.t("dialogs:import.failed", { count: progress.failed }) }
      : {}),
    variant: progress.failed > 0 ? "error" : "success",
  });
}

/**
 * Computer `machine` (re)connected (ADR-134): the frames it sent while away
 * are lost, so each run this view follows there is read again. One it says
 * has ended ends here once; one it no longer has (its daemon restarted) is
 * dropped, out of the dialog too.
 */
export async function reconcileImports(machine: MachineKey): Promise<void> {
  const asked = [...mine].filter(([, on]) => on === machine).map(([id]) => id);
  const target = asked.length > 0 ? importTarget(machine) : null;
  if (!target) return;
  let now: ImportProgress | null;
  try {
    const response = (await target.ref.client.request({
      type: "session_import_status",
      host: target.host,
    } as ClientRequest)) as ResponseBody;
    if (response.type !== "session_import_status") return;
    now = response.progress;
  } catch {
    // The next connection asks again.
    return;
  }
  for (const id of asked) {
    // A frame may have ended it while the status was read.
    if (!mine.has(id)) continue;
    if (now?.import_id === id) {
      applyImportEvent(now, machine);
      continue;
    }
    mine.delete(id);
    if (state.progress?.import_id === id) set({ progress: null });
  }
}

// Frames come from every connected computer, each naming its own; one from
// a computer no longer connected is dropped.
onImportFrame((event, source) => {
  const machine = frameMachine(source, frontMachine());
  if (machine !== null) applyImportEvent(event.progress, machine);
});

try {
  onMachineReady((key) => void reconcileImports(key));
} catch {
  // A test that replaces the app store has no handshakes to hear.
}
