import type {
  AccountLimitsReport,
  HarnessModelCatalog,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  ImportEvent,
  LocalServersView,
  ProjectActionEvent,
  ProjectCloneEvent,
  ProxyEvent,
  ScheduleEvent,
  UsageStreamEvent,
} from "@/gen";

/**
 * Ephemeral server frames do not belong to the journal, so they bypass the
 * app store's ordered event queue. Feature stores subscribe here instead of
 * importing each other, which keeps `appStore` free of feature knowledge.
 *
 * Every frame names the client it arrived on. Each connected computer has
 * its own client (ADR-115), and the feature stores here show the computer in
 * front only: a frame from a computer kept in the background is dropped
 * before any listener sees it. That computer's stores read again when it
 * comes to the front. The source is a required argument of every `emit`, so
 * a new kind of frame cannot leak another computer's data by forgetting it.
 *
 * A few frames are about one computer's own work that the person started
 * there and must hear the end of wherever it is now (a clone, an import): those are
 * delivered from every connected computer, and their listeners resolve the
 * computer with [`frameMachine`] (ADR-134).
 */

/** The client a frame arrived on. */
export type FrameSource = object;

let frontTest: ((source: FrameSource) => boolean) | null = null;

/**
 * Names the test for the computer in front. The app store sets it once; with
 * none set (a client used on its own, as in tests) every frame is delivered.
 */
export function setFrameFront(test: ((source: FrameSource) => boolean) | null): void {
  frontTest = test;
}

/** Whether a frame from `source` reaches the feature stores. */
export function isFrontSource(source: FrameSource): boolean {
  return frontTest === null || frontTest(source);
}

let machineOf: ((source: FrameSource) => string | null) | null = null;

/** Names how a frame's client maps to its computer. The app store sets it once. */
export function setFrameMachine(resolve: ((source: FrameSource) => string | null) | null): void {
  machineOf = resolve;
}

/**
 * The computer a frame came from, or null when it is no longer connected.
 * With no resolver set (a client used on its own, as in tests) it is
 * `fallback`, the caller's idea of the computer in front.
 */
export function frameMachine(source: FrameSource, fallback: string): string | null {
  return machineOf === null ? fallback : machineOf(source);
}

type FrameListener<T> = (value: T, source: FrameSource) => void;

/** A frame kind; `everyComputer` delivers it from background computers too. */
function frameChannel<T>({ everyComputer = false }: { everyComputer?: boolean } = {}) {
  const listeners = new Set<FrameListener<T>>();
  return {
    on(listener: FrameListener<T>): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit(source: FrameSource, value: T): void {
      if (!everyComputer && !isFrontSource(source)) return;
      for (const listener of [...listeners]) listener(value, source);
    },
  };
}

const usage = frameChannel<UsageStreamEvent>();
const accountLimits = frameChannel<AccountLimitsReport>();
const proxy = frameChannel<ProxyEvent>();
const harness = frameChannel<HarnessUpdateEvent>();
const harnessSetup = frameChannel<HarnessSetupEvent>();
// Settings lists every computer's tasks (ADR-159): each frame goes to its own
// computer's list.
const schedule = frameChannel<ScheduleEvent>({ everyComputer: true });
// An import or a clone ends on the computer it ran on, in front or not: its
// projects join that computer's list and its toast names it (ADR-134).
const importRun = frameChannel<ImportEvent>({ everyComputer: true });
const projectClone = frameChannel<ProjectCloneEvent>({ everyComputer: true });
const harnessModels = frameChannel<HarnessModelCatalog>();
// A rein.json action's run (ADR-147): the thread view in front shows it.
const projectAction = frameChannel<ProjectActionEvent>();
// A thread's dev servers. A forward to a page kept open in the system browser
// follows its thread on its own computer's client, in front or not, and the
// store keys every answer by that client (ADR-158).
const localServers = frameChannel<LocalServersView>({ everyComputer: true });

export const onUsageFrame = usage.on;
export const emitUsageFrame = usage.emit;

/** A new read of every account, pushed after each background or manual read. */
export const onAccountLimitsFrame = accountLimits.on;
export const emitAccountLimitsFrame = accountLimits.emit;

export const onProxyFrame = proxy.on;
export const emitProxyFrame = proxy.emit;

export const onHarnessFrame = harness.on;
export const emitHarnessFrame = harness.emit;

/** Harness install and sign-in progress (ADR-116). */
export const onHarnessSetupFrame = harnessSetup.on;
export const emitHarnessSetupFrame = harnessSetup.emit;

export const onScheduleFrame = schedule.on;
export const emitScheduleFrame = schedule.emit;

export const onImportFrame = importRun.on;
export const emitImportFrame = importRun.emit;

export const onProjectCloneFrame = projectClone.on;
export const emitProjectCloneFrame = projectClone.emit;

export const onHarnessModelsFrame = harnessModels.on;
export const emitHarnessModelsFrame = harnessModels.emit;

/** A `rein.json` action started, ended or was skipped (ADR-147). */
export const onProjectActionFrame = projectAction.on;
export const emitProjectActionFrame = projectAction.emit;
/** A watched thread's dev servers changed (ADR-158). */
export const onLocalServersFrame = localServers.on;
export const emitLocalServersFrame = localServers.emit;
