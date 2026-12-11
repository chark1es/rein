/**
 * Discovery and import of conversations Claude Code and Codex already saved.
 *
 * The daemon scans real transcripts; this store only shows what it found and
 * relays the person's selection. Progress arrives as transient frames, so a
 * run keeps going if the dialog is closed and a reopening view asks the daemon
 * for the current state.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ImportProgress, ImportScan, ProtoError, ResponseBody } from "@/gen";
import { clientProto, errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  frontMachine,
  getState,
  type MachineRef,
  machineRef,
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
  /** The current or most recent run. */
  progress: ImportProgress | null;
  /** A start that the daemon refused. */
  starting: boolean;
  /**
   * The computer the scan, selection and progress above are (ADR-134): the
   * Add project dialog's, captured when its scan starts. Every request and
   * the list refresh after a run go to it; a scan of another computer
   * replaces all of it, never mixes with it.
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
  wasRunning = false;
  scanRequest = 0;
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
    wasRunning = false;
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
    // A reopened dialog may land mid-run; the daemon keeps the current state.
    void refreshStatus(ref, host, request);
  } catch (error) {
    if (!current()) return;
    const proto = toProtoError(error);
    set({
      loading: false,
      error: proto,
    });
  }
}

async function refreshStatus(ref: MachineRef, host: string, request: number): Promise<void> {
  try {
    const response = (await ref.client.request({
      type: "session_import_status",
      host,
    } as ClientRequest)) as ResponseBody;
    if (request !== scanRequest || state.machine !== ref.machine) return;
    if (response.type === "session_import_status" && response.progress) {
      set({ progress: response.progress });
    }
  } catch {
    // Progress is informational; a failed read leaves the last frame in place.
  }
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
 * Starts importing the checked projects on computer `machine` (the one whose
 * scan is shown when absent). A selection made on another computer is not
 * this one's and imports nothing.
 */
export async function startImport(machine?: MachineKey | null): Promise<void> {
  const key = machine ?? state.machine;
  const target = key === state.machine ? importTarget(key) : null;
  if (!target && key === state.machine) {
    pushToast({
      title: i18n.t("shell:projectImport.startFailed"),
      description: i18n.t("shell:errors.noHost.message"),
      variant: "error",
    });
    return;
  }
  if (!target || state.selected.length === 0) {
    pushToast({
      title: i18n.t("shell:projectImport.chooseFirst"),
      description: i18n.t("shell:projectImport.checkOne"),
      variant: "info",
    });
    return;
  }
  const { ref, host } = target;
  set({ starting: true });
  try {
    const response = (await ref.client.request({
      type: "import_sessions",
      host,
      projects: state.selected,
    } as ClientRequest)) as ResponseBody;
    // The dialog moved to another computer meanwhile: this run is the old
    // one's, and its progress is not shown under the new one's name.
    if (state.machine !== ref.machine) return;
    if (response.type !== "session_import_status" || !response.progress) {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    set({ progress: response.progress, starting: false });
  } catch (error) {
    if (state.machine !== ref.machine) return;
    const proto = toProtoError(error);
    set({ starting: false });
    pushToast({
      title: i18n.t("shell:projectImport.startFailed"),
      description: importErrorText(proto),
      variant: "error",
    });
  }
}

let wasRunning = false;

/**
 * Applies one transient progress frame from computer `from` (the shown
 * scan's when absent); another computer's run is not the one shown.
 */
export function applyImportEvent(progress: ImportProgress, from?: MachineKey | null): void {
  if (from !== undefined && from !== state.machine) return;
  const finished = wasRunning && !progress.running;
  wasRunning = progress.running;
  set({ progress });
  if (finished) {
    // The imported threads arrived as ordinary journal events; refresh what
    // the dialog shows and register the newly added projects. A list asked
    // before the import ended would miss them: this one supersedes it.
    void loadProjects(state.machine ?? undefined, { force: true });
    void loadImportScan(state.machine);
  }
}
