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
 */
type UsageListener = (event: UsageStreamEvent) => void;
type ProxyListener = (event: ProxyEvent) => void;
type ScheduleListener = (event: ScheduleEvent) => void;

const usageListeners = new Set<UsageListener>();
const proxyListeners = new Set<ProxyListener>();
const scheduleListeners = new Set<ScheduleListener>();

export function onUsageFrame(listener: UsageListener): () => void {
  usageListeners.add(listener);
  return () => {
    usageListeners.delete(listener);
  };
}

export function emitUsageFrame(event: UsageStreamEvent): void {
  for (const listener of usageListeners) listener(event);
}

/**
 * `source` is the client that received the frame, so a store can ignore a
 * frame from a client that a machine switch has since replaced.
 */
type AccountLimitsListener = (report: AccountLimitsReport, source?: unknown) => void;

const accountLimitsListeners = new Set<AccountLimitsListener>();

/** A new read of every account, pushed after each background or manual read. */
export function onAccountLimitsFrame(listener: AccountLimitsListener): () => void {
  accountLimitsListeners.add(listener);
  return () => {
    accountLimitsListeners.delete(listener);
  };
}

export function emitAccountLimitsFrame(report: AccountLimitsReport, source?: unknown): void {
  for (const listener of accountLimitsListeners) listener(report, source);
}

export function onProxyFrame(listener: ProxyListener): () => void {
  proxyListeners.add(listener);
  return () => {
    proxyListeners.delete(listener);
  };
}

export function emitProxyFrame(event: ProxyEvent): void {
  for (const listener of proxyListeners) listener(event);
}

type HarnessListener = (event: HarnessUpdateEvent) => void;

const harnessListeners = new Set<HarnessListener>();

export function onHarnessFrame(listener: HarnessListener): () => void {
  harnessListeners.add(listener);
  return () => {
    harnessListeners.delete(listener);
  };
}

export function emitHarnessFrame(event: HarnessUpdateEvent): void {
  for (const listener of harnessListeners) listener(event);
}

type HarnessSetupListener = (event: HarnessSetupEvent) => void;

const harnessSetupListeners = new Set<HarnessSetupListener>();

/** Harness install and sign-in progress (ADR-116). */
export function onHarnessSetupFrame(listener: HarnessSetupListener): () => void {
  harnessSetupListeners.add(listener);
  return () => {
    harnessSetupListeners.delete(listener);
  };
}

export function emitHarnessSetupFrame(event: HarnessSetupEvent): void {
  for (const listener of harnessSetupListeners) listener(event);
}

export function onScheduleFrame(listener: ScheduleListener): () => void {
  scheduleListeners.add(listener);
  return () => {
    scheduleListeners.delete(listener);
  };
}

export function emitScheduleFrame(event: ScheduleEvent): void {
  for (const listener of scheduleListeners) listener(event);
}

type ImportListener = (event: ImportEvent) => void;

const importListeners = new Set<ImportListener>();

export function onImportFrame(listener: ImportListener): () => void {
  importListeners.add(listener);
  return () => {
    importListeners.delete(listener);
  };
}

export function emitImportFrame(event: ImportEvent): void {
  for (const listener of importListeners) listener(event);
}

type ProjectCloneListener = (event: ProjectCloneEvent) => void;

const projectCloneListeners = new Set<ProjectCloneListener>();

export function onProjectCloneFrame(listener: ProjectCloneListener): () => void {
  projectCloneListeners.add(listener);
  return () => {
    projectCloneListeners.delete(listener);
  };
}

export function emitProjectCloneFrame(event: ProjectCloneEvent): void {
  for (const listener of projectCloneListeners) listener(event);
}

type HarnessModelsListener = (catalog: HarnessModelCatalog) => void;

const harnessModelsListeners = new Set<HarnessModelsListener>();

export function onHarnessModelsFrame(listener: HarnessModelsListener): () => void {
  harnessModelsListeners.add(listener);
  return () => {
    harnessModelsListeners.delete(listener);
  };
}

export function emitHarnessModelsFrame(catalog: HarnessModelCatalog): void {
  for (const listener of harnessModelsListeners) listener(catalog);
}
