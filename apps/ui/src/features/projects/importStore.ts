/**
 * Discovery and import of conversations Claude Code and Codex already saved.
 *
 * The daemon scans real transcripts; this store only shows what it found and
 * relays the person's selection. Progress arrives as transient frames, so a
 * run keeps going if the dialog is closed.
 *
 * A run's end is handled here, once, for every connected computer (ADR-134):
 * it refreshes that computer's projects, and a run started here that the
 * dialog no longer shows ends in a toast. The dialog shows only the run it
 * started itself, on its own computer, and nothing else while it runs
 * (rule 4): closing it, choosing another computer or a scan of another
 * computer detaches the run, and no later dialog takes it up again. Frames
 * sent while a computer was away are lost, so each (re)connect of a computer
 * with a run this view follows reads that run again: one that ended
 * meanwhile ends here once, and one its daemon no longer has is dropped. A
 * start whose reply never came (the connection dropped after it was sent)
 * is followed the same way: each start sends a random submission id, the
 * daemon echoes it in the run's status, and its computer's next status read
 * adopts the run only when that id is this start's, once. A daemon that
 * echoes no id (an older one) is never guessed at.
 */
import { useSyncExternalStore } from "react";

import type { ClientRequest, ImportProgress, ImportScan, ProtoError, ResponseBody } from "@/gen";
import { neverDispatched, outcomeUnknown } from "@/lib/client/client";
import { clientProto, errorWords, toProtoError } from "@/lib/client/errors";
import { frameMachine, onImportFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  frontMachine,
  getState,
  type MachineRef,
  machineRef,
  newStartId,
  onMachineReady,
  pushToast,
  sliceFor,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { isRetired, onOwnerRetired, pageOwner } from "@/lib/store/pageOwner";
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
   * The run the Add project dialog started, while the dialog shows it (open,
   * on its computer, not detached). While it runs the dialog shows nothing
   * else (ADR-134 rule 4); the Welcome page's pane only mirrors it.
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

// Both requests scan the transcripts. On a cold cache a removed worktree
// can require reading to the end to find a later working folder.
const DISCOVERY_TIMEOUT_MS = 60_000;

/**
 * The latest scan asked. An answer to an earlier one (the dialog moved to
 * another computer, or asked again) is dropped, like a folder listing in
 * `useFolderBrowser`.
 */
let scanRequest = 0;
/** Whose scan it is (`pageOwner.ts`): another computer can come to have the key. */
let scanOwner: string | null = null;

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
 * Starts sent whose reply never came: the connection dropped, or the request
 * timed out, after it was written, so the daemon may have taken it (ADR-134
 * rule 2). By submission id, the random id each start sends and the daemon
 * echoes in the run's status, with the start's computer. That computer's next
 * status read settles each once: with the run that carries the start's id
 * (running or ended), which the start then follows as if its reply had named
 * it, or with null. Never with a run that carries another id or none: that
 * is another device's, an earlier one's, or an older daemon's.
 */
const unanswered = new Map<
  string,
  { machine: MachineKey; settle: (run: ImportProgress | null) => void }
>();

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

onOwnerRetired(() => {
  if (scanOwner === null || !isRetired(scanOwner)) return;
  scanOwner = null;
  scanRequest += 1;
  session += 1;
  set({
    machine: null,
    scan: null,
    loading: false,
    error: null,
    selected: [],
    progress: null,
    starting: false,
  });
});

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
  unanswered.clear();
  scanRequest = 0;
  scanOwner = null;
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
  scanOwner = pageOwner(ref.machine);
  const current = () => request === scanRequest && state.machine === ref.machine;
  set({ loading: true, error: null });
  try {
    const response = (await ref.client.request(
      { type: "scan_session_imports", host } as ClientRequest,
      { timeoutMs: DISCOVERY_TIMEOUT_MS },
    )) as ResponseBody;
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
 * The dialog closed or moved to another computer: the run it shows goes on
 * without it and ends in a toast (ADR-134). The scan stays, as a cache for
 * the next look.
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
  // This start's identity, before it is sent: its computer and a random id
  // the daemon keeps with the run and echoes back.
  const submission = newStartId();
  set({ starting: true });
  let run: ImportProgress;
  try {
    const response = (await ref.client.request(
      {
        type: "import_sessions",
        host,
        projects: state.selected,
        submission_id: submission,
      } as ClientRequest,
      { timeoutMs: DISCOVERY_TIMEOUT_MS },
    )) as ResponseBody;
    if (response.type !== "session_import_status" || !response.progress) {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`Unexpected answer \`${response.type}\`.`);
    }
    run = response.progress;
  } catch (error) {
    const proto = toProtoError(error);
    // A daemon's refusal, or a request that never left: it did not start.
    if (!outcomeUnknown(error) || neverDispatched(error)) {
      if (own === session) set({ starting: false });
      pushToast({
        title: i18n.t("shell:projectImport.startFailed"),
        description: importErrorText(proto),
        variant: "error",
      });
      return;
    }
    // Sent, but no reply: the daemon may be running it. The dialog keeps
    // showing it (interrupted while its computer is away) until that
    // computer says what it runs.
    const adopted = await new Promise<ImportProgress | null>((settle) => {
      unanswered.set(submission, { machine: ref.machine, settle });
      void reconcileImports(ref.machine);
    });
    if (adopted === null) {
      if (own === session) set({ starting: false });
      pushToast({
        title: i18n.t("shell:projectImport.unconfirmed"),
        description: importErrorText(proto),
        variant: "error",
      });
      return;
    }
    run = adopted;
  }
  const progress = ends.get(run.import_id) ?? run;
  if (own === session) set({ progress, starting: false });
  mine.set(progress.import_id, ref.machine);
  if (!progress.running) applyImportEvent(progress, ref.machine);
}

/**
 * Applies one progress snapshot from computer `from`. The dialog follows it
 * only when it is the run it shows (`shown`); any run's end refreshes
 * `from`'s projects, and one started here that the dialog no longer shows
 * (closed, or moved to another computer) says how it went in a toast.
 */
export function applyImportEvent(progress: ImportProgress, from: MachineKey): void {
  const shown = state.machine === from && state.progress?.import_id === progress.import_id;
  if (shown) set({ progress });
  if (progress.running) return;
  if (!ends.has(progress.import_id)) {
    ends.set(progress.import_id, progress);
    // The imported threads arrived as ordinary journal events; register the
    // newly added projects, once per run. A list asked before the import
    // ended would miss them: this one supersedes it.
    void loadProjects(from, { force: true });
  }
  if (!mine.delete(progress.import_id)) return;
  if (shown) {
    // The dialog shows the result in place.
    void loadImportScan(from);
    return;
  }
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
 * dropped, out of the dialog too. A start there that never had its reply
 * takes the run the daemon reports only when it carries that start's
 * submission id, once; otherwise it did not start, or its daemon echoes no
 * id, and it says it couldn't confirm (an ended run's projects are read).
 */
export async function reconcileImports(machine: MachineKey): Promise<void> {
  const asked = [...mine].filter(([, on]) => on === machine).map(([id]) => id);
  const waiting = [...unanswered].filter(([, start]) => start.machine === machine);
  const target = asked.length > 0 || waiting.length > 0 ? importTarget(machine) : null;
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
  // Each settled once: a status read that answered first already did.
  for (const [submission, start] of waiting) {
    if (unanswered.get(submission) !== start) continue;
    unanswered.delete(submission);
    const ours = now !== null && now.submission_id === submission && !mine.has(now.import_id);
    // A run that ended unheard and is not this start's still had its
    // projects added: they are read.
    if (!ours && now && !now.running) applyImportEvent(now, machine);
    start.settle(ours ? now : null);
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
