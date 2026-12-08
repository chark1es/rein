import type {
  AccountLimitsReport,
  HarnessModelCatalog,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  ImportEvent,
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

type FrameListener<T> = (value: T, source: FrameSource) => void;

function frameChannel<T>() {
  const listeners = new Set<FrameListener<T>>();
  return {
    on(listener: FrameListener<T>): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit(source: FrameSource, value: T): void {
      if (!isFrontSource(source)) return;
      for (const listener of [...listeners]) listener(value, source);
    },
  };
}

const usage = frameChannel<UsageStreamEvent>();
const accountLimits = frameChannel<AccountLimitsReport>();
const proxy = frameChannel<ProxyEvent>();
const harness = frameChannel<HarnessUpdateEvent>();
const harnessSetup = frameChannel<HarnessSetupEvent>();
const schedule = frameChannel<ScheduleEvent>();
const importRun = frameChannel<ImportEvent>();
const projectClone = frameChannel<ProjectCloneEvent>();
const harnessModels = frameChannel<HarnessModelCatalog>();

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
