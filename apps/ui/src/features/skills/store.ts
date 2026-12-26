/**
 * The Skills surface state.
 *
 * The daemon owns the registry, where each skill is placed and sync, which
 * it runs on its own (ADR-130). This module sends the `skills_*` requests,
 * keeps the last inventory and applies the transient `SkillsChanged` /
 * `SyncStatus` events. The per-skill switch and the per-harness checks are
 * optimistic and roll back with an explanation when the daemon refuses.
 */
import { useSyncExternalStore } from "react";
import type {
  ClientRequest,
  Event,
  HarnessKind,
  HostId,
  ProtoError,
  ResponseBody,
  SkillConflict,
  SkillConflictResolution,
  SkillDiff,
  SkillDisabledAction,
  SkillImportCandidate,
  SkillImportPreview,
  SkillInventory,
  SkillManagedChoice,
  SkillManagedPreview,
  SkillPackageEntry,
  SkillPackageTool,
  SkillSource,
  SkillSummary,
  SkillSyncStatus,
} from "@/gen";
import { clientProto, toProtoError } from "@/lib/client/errors";
import { HARNESS_LABELS } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient, getState, onClientChange, pushToast } from "@/lib/store/appStore";

export type SkillsState = {
  host: HostId | null;
  bulkBusy: boolean;
  /** Unresolved refusals survive leaving Skills and switching computers. */
  bulkReports: ReadonlyMap<HostId, SkillChangeResult>;
  inventory: SkillInventory | null;
  loading: boolean;
  refreshing: boolean;
  /** Why the inventory could not load, kept as sent so a client error relabels. */
  error: ProtoError | null;
  /** Which request failed, worded by the page as `library:errors.actions.<kind>`. */
  errorAction: SkillsAction | null;
  conflicts: SkillConflict[];
  preview: SkillImportPreview | null;
  previewing: boolean;
  diff: SkillDiff | null;
  sync: SkillSyncStatus | null;
  checkedAt: number | null;
  pending: Record<string, boolean>;
};

/** A request whose failure the Skills page shows in its error banner. */
export type SkillsAction = "listSkills";

const initialState: SkillsState = {
  host: null,
  bulkBusy: false,
  bulkReports: new Map(),
  inventory: null,
  loading: false,
  refreshing: false,
  error: null,
  errorAction: null,
  conflicts: [],
  preview: null,
  previewing: false,
  diff: null,
  sync: null,
  checkedAt: null,
  pending: {},
};

let state: SkillsState = initialState;
let loadRevision = 0;
let refreshAfterBulk = false;
// A computer switch invalidates the inventory load, but requests already
// sent can still fail. Only the latest batch on that computer may report.
const bulkRevisions = new Map<HostId, number>();
const listeners = new Set<() => void>();

function set(patch: Partial<SkillsState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function getSkillsState(): SkillsState {
  return state;
}

type SkillsRequest = Extract<ClientRequest, { type: `skills_${string}` }>;

/** Test seam: answer `skills_*` requests without a socket. */
let sendImpl: ((request: SkillsRequest) => Promise<ResponseBody>) | null = null;

export function setSkillsRequesterForTests(
  next: ((request: SkillsRequest) => Promise<ResponseBody>) | null,
): void {
  sendImpl = next;
}

async function send(request: SkillsRequest): Promise<ResponseBody> {
  if (sendImpl) return sendImpl(request);
  return (await getClient().request(request as never)) as unknown as ResponseBody;
}

export function resetSkillsStore(): void {
  loadRevision++;
  bulkRevisions.clear();
  state = initialState;
  for (const listener of listeners) listener();
}

export function useSkills<T>(selector: (value: SkillsState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

/** The host id the daemon reports for its own machine. */
export function skillsHost(): HostId | null {
  return getState().localHostId;
}

/**
 * Fills the fields an older daemon leaves out (before managed mode, ADR-076,
 * and before one switch per skill, ADR-130), so the page can read them
 * without guarding each one.
 */
function normalise(inventory: SkillInventory): SkillInventory {
  return {
    ...inventory,
    sync: inventory.sync ?? null,
    managed: inventory.managed ?? false,
    managed_labs: inventory.managed_labs ?? false,
    shared_root: inventory.shared_root ?? null,
    links: inventory.links ?? true,
    duplicates: inventory.duplicates ?? [],
    twins: inventory.twins ?? [],
    skills: inventory.skills.map(normaliseSkill),
    disabled: (inventory.disabled ?? []).map((entry) => ({
      ...entry,
      imported_as: entry.imported_as ?? null,
      original_incomplete: entry.original_incomplete ?? false,
    })),
    harnesses: inventory.harnesses.map((entry) => ({
      ...entry,
      also_reads: entry.also_reads ?? [],
      reads: entry.reads ?? (entry.user_root ? [entry.user_root] : []),
    })),
  };
}

function normaliseSkill(skill: SkillSummary): SkillSummary {
  return {
    ...skill,
    skills_sh: skill.skills_sh ?? null,
    installs: skill.installs.map((install) => ({
      ...install,
      from: install.from ?? null,
      seen: install.seen ?? (install.installed ? 1 : 0),
      copy_fallback: install.copy_fallback ?? false,
    })),
  };
}

/** Whether a skill is on: some harness on this machine has it selected. */
export function isSkillOn(skill: SkillSummary): boolean {
  return skill.installs.some((install) => install.enabled);
}

/**
 * Whether the row needs a warning mark: a conflict, a duplicate, a harness
 * it is on for that does not see it, or one that sees an older version.
 */
export function skillNeedsAttention(
  skill: SkillSummary,
  inventory: SkillInventory | null,
): boolean {
  if (skill.conflicts > 0) return true;
  if (inventory?.duplicates.some((duplicate) => duplicate.name === skill.name)) return true;
  return skill.installs.some(
    (install) =>
      install.enabled &&
      (!install.installed || (install.version !== null && install.version !== skill.version)),
  );
}

function fail(action: SkillsAction, error: unknown): ProtoError {
  const proto = toProtoError(error);
  set({ loading: false, refreshing: false, previewing: false, error: proto, errorAction: action });
  return proto;
}

function toggleFailedTitle(enabled: boolean, skill: string | undefined, harness: string): string {
  if (skill) {
    return i18n.t(enabled ? "shell:skills.enableFailed" : "shell:skills.disableFailed", {
      skill,
      harness,
    });
  }
  return i18n.t(
    enabled ? "shell:skills.enableFailedUnnamed" : "shell:skills.disableFailedUnnamed",
    {
      harness,
    },
  );
}

/** Loads the inventory and unresolved conflicts. */
export async function loadSkills(options: { force?: boolean } = {}): Promise<void> {
  const host = skillsHost();
  if (!host) {
    set({
      loading: false,
      error: clientProto("unsupported", "noHost"),
      errorAction: null,
    });
    return;
  }
  if (state.host !== host) set({ ...initialState, host, bulkReports: state.bulkReports });
  // Each successful write emits SkillsChanged. One list after the batch
  // includes all those changes, including moved folders and conflicts.
  if (state.bulkBusy) {
    refreshAfterBulk = true;
    return;
  }
  if (state.loading || (state.refreshing && !options.force)) return;
  const revision = ++loadRevision;
  set({
    loading: state.inventory === null,
    refreshing: state.inventory !== null,
    error: null,
    errorAction: null,
  });
  try {
    const [inventory, conflicts] = await Promise.all([
      send({ type: "skills_list", host }),
      send({ type: "skills_conflicts", host }).catch(() => ({
        type: "skill_conflicts" as const,
        conflicts: [],
      })),
    ]);
    if (revision !== loadRevision) return;
    if (inventory.type !== "skills") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${inventory.type}\`, not the skill inventory.`);
    }
    set({
      inventory: normalise(inventory.inventory),
      // The daemon reports its live sign-in state with the inventory, so the
      // status line is right before its first sync event arrives.
      sync: inventory.inventory.sync ?? state.sync,
      conflicts: conflicts.type === "skill_conflicts" ? conflicts.conflicts : [],
      loading: false,
      refreshing: false,
      error: null,
      errorAction: null,
      checkedAt: Date.now(),
    });
  } catch (error) {
    if (revision === loadRevision) fail("listSkills", error);
  }
}

function replaceSkill(raw: SkillSummary): SkillInventory | null {
  if (!state.inventory) return null;
  const skill = normaliseSkill(raw);
  const exists = state.inventory.skills.some((entry) => entry.id === skill.id);
  const skills = exists
    ? state.inventory.skills.map((entry) => (entry.id === skill.id ? skill : entry))
    : [...state.inventory.skills, skill];
  skills.sort((left, right) => left.name.localeCompare(right.name));
  return { ...state.inventory, skills };
}

/** Adds a skill from a folder, a pinned git commit or a harness directory. */
export async function addSkill(input: {
  source: SkillSource;
  harnesses: HarnessKind[];
  name?: string | null;
}): Promise<SkillSummary | null> {
  const host = skillsHost();
  if (!host) return null;
  try {
    const response = await send({
      type: "skills_add",
      host,
      source: input.source,
      harnesses: input.harnesses,
      name: input.name ?? null,
    });
    if (response.type !== "skill_added") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the added skill.`);
    }
    set({ inventory: replaceSkill(response.skill), checkedAt: Date.now() });
    await loadSkills({ force: true });
    return response.skill;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.addFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("shell:skills.checkSkillFile"),
      ]),
      variant: "error",
    });
    return null;
  }
}

/** Replaces a skill's current version from a source. */
export async function updateSkill(skillId: string, source: SkillSource): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  try {
    const response = await send({ type: "skills_update", host, skill_id: skillId, source });
    if (response.type !== "skill_added") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the updated skill.`);
    }
    set({ inventory: replaceSkill(response.skill), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.updateFailed"),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("shell:skills.unchanged")]),
      variant: "error",
    });
    return false;
  }
}

async function requestSkillRemoval(host: HostId, skillId: string): Promise<void> {
  const reply = await send({ type: "skills_remove", host, skill_id: skillId });
  if (reply.type !== "ack") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug
    throw new Error(`Expected ack, got ${reply.type}.`);
  }
}

async function requestSkillSwitch(
  host: HostId,
  skillId: string,
  on: boolean,
): Promise<SkillSummary> {
  const reply = await send({ type: "skills_set_on", host, skill_id: skillId, on });
  if (reply.type !== "skill_added" || reply.skill.id !== skillId) {
    // i18n-ignore-next-line: a reply of the wrong type is a bug
    throw new Error(`Expected the updated skill, got ${reply.type}.`);
  }
  return reply.skill;
}

export type SkillAction = "enable" | "disable" | "remove";
export type SkillChangeResult = {
  action: SkillAction;
  succeeded: number;
  failures: { id: string; name: string; error: ProtoError }[];
};

export function clearSkillReport(): void {
  const host = skillsHost();
  if (!host || state.host !== host || !state.bulkReports.has(host)) return;
  const bulkReports = new Map(state.bulkReports);
  bulkReports.delete(host);
  set({ bulkReports });
}

/**
 * Pipeline a few existing requests across the relay. The daemon serializes
 * folder operations. Apply only confirmed rows together, so a refusal never
 * rolls back a neighbouring skill or produces a stack of error toasts.
 */
export async function changeSkills(
  action: SkillAction,
  ids: string[],
): Promise<SkillChangeResult | null> {
  const host = skillsHost();
  if (
    !host ||
    state.host !== host ||
    !state.inventory ||
    state.bulkBusy ||
    Object.keys(state.pending).length
  )
    return null;
  const selected = new Set(ids);
  const rows = state.inventory.skills.filter((skill) => selected.has(skill.id));
  if (!rows.length) return null;

  const revision = ++loadRevision;
  bulkRevisions.set(host, revision);
  refreshAfterBulk = state.refreshing;
  set({ bulkBusy: true, refreshing: false });
  const changes = new Map<string, SkillSummary | null>();
  const failures: SkillChangeResult["failures"] = [];
  const current = () => revision === loadRevision && host === skillsHost();
  const queue = rows.values();
  async function worker(target: HostId) {
    for (const { id, name } of queue) {
      if (!current()) return;
      try {
        if (action === "remove") {
          await requestSkillRemoval(target, id);
          changes.set(id, null);
        } else {
          changes.set(
            id,
            normaliseSkill(await requestSkillSwitch(target, id, action === "enable")),
          );
        }
      } catch (error) {
        failures.push({ id, name, error: toProtoError(error) });
      }
    }
  }

  try {
    await Promise.all(Array.from({ length: Math.min(4, rows.length) }, () => worker(host)));
    if (bulkRevisions.get(host) !== revision) return null;
    const result = { action, succeeded: changes.size, failures };
    const bulkReports = new Map(state.bulkReports);
    if (failures.length) bulkReports.set(host, result);
    else bulkReports.delete(host);
    if (!current() || !state.inventory) {
      set({ bulkReports });
      return null;
    }
    const skills = state.inventory.skills.flatMap((skill) => {
      const change = changes.get(skill.id);
      return change === null ? [] : [change ?? skill];
    });
    set({ inventory: { ...state.inventory, skills }, checkedAt: Date.now(), bulkReports });
    return result;
  } finally {
    if (bulkRevisions.get(host) === revision) bulkRevisions.delete(host);
    if (revision === loadRevision) {
      set({ bulkBusy: false });
      if (refreshAfterBulk && current()) void loadSkills({ force: true });
    }
  }
}

/** Removes the registry row and every rein-managed copy. */
export async function removeSkill(skillId: string): Promise<boolean> {
  const host = skillsHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const before = state.inventory;
  const key = `${skillId}:remove`;
  if (state.pending[key]) return false;
  set({
    pending: { ...state.pending, [key]: true },
    inventory: {
      ...before,
      skills: before.skills.filter((skill) => skill.id !== skillId),
    },
  });
  try {
    await requestSkillRemoval(host, skillId);
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (state.host !== host) return false;
    set({ inventory: before });
    pushToast({
      title: i18n.t("shell:skills.removeFailed"),
      description: joinSentences([proto.message, i18n.t("shell:skills.stillRegistered")]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    set({ pending });
  }
}

/**
 * Enables or disables one harness on this machine.
 *
 * The switch and the installed flag move immediately; the daemon response (or
 * a rejection) is authoritative, so a failure restores the whole row.
 */
export async function setSkillEnabled(
  skillId: string,
  harness: HarnessKind,
  enabled: boolean,
): Promise<boolean> {
  const host = skillsHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const before = state.inventory;
  const optimism = state.inventory.skills.map((skill) => {
    if (skill.id !== skillId) return skill;
    return {
      ...skill,
      installs: skill.installs.map((install) =>
        install.harness === harness
          ? {
              ...install,
              enabled,
              installed: enabled ? true : install.installed,
              managed: enabled ? true : install.managed,
            }
          : install,
      ),
    };
  });
  const key = `${skillId}:${harness}`;
  set({
    inventory: { ...state.inventory, skills: optimism },
    pending: { ...state.pending, [key]: true },
  });
  try {
    const response = await send({
      type: "skills_set_enabled",
      host,
      skill_id: skillId,
      harness,
      enabled,
    });
    if (response.type !== "skill_added") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the updated skill.`);
    }
    if (state.host !== host) return false;
    set({ inventory: replaceSkill(response.skill), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (state.host !== host) return false;
    set({ inventory: before });
    const skill = before.skills.find((entry) => entry.id === skillId);
    pushToast({
      title: toggleFailedTitle(enabled, skill?.name, HARNESS_LABELS[harness]),
      description: joinSentences([proto.message, i18n.t("shell:skills.switchBack"), proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    set({ pending });
  }
}

/**
 * Turns one skill on (every harness on this machine sees it once) or off
 * (none does). The switch moves at once; a refusal puts it back and says why.
 */
export async function setSkillOn(skillId: string, on: boolean): Promise<boolean> {
  const host = skillsHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const before = state.inventory;
  const available = new Set(
    before.harnesses.filter((entry) => entry.detected).map((entry) => entry.harness),
  );
  const optimism = before.skills.map((skill) =>
    skill.id === skillId
      ? {
          ...skill,
          installs: skill.installs.map((install) => ({
            ...install,
            enabled: on && available.has(install.harness),
          })),
        }
      : skill,
  );
  const key = `${skillId}:on`;
  set({
    inventory: { ...before, skills: optimism },
    pending: { ...state.pending, [key]: true },
  });
  try {
    const skill = await requestSkillSwitch(host, skillId, on);
    if (state.host !== host) return false;
    set({ inventory: replaceSkill(skill), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (state.host !== host) return false;
    set({ inventory: before });
    const name = before.skills.find((entry) => entry.id === skillId)?.name ?? skillId;
    pushToast({
      title: i18n.t(on ? "shell:skills.turnOnFailed" : "shell:skills.turnOffFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:skills.switchBack"), proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    set({ pending });
  }
}

/** Keeps one folder of a duplicated skill; the others are set aside. */
export async function resolveSkillDuplicate(name: string, keepPath: string): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  const key = `duplicate:${name}`;
  set({ pending: { ...state.pending, [key]: true } });
  try {
    const response = await send({
      type: "skills_resolve_duplicate",
      host,
      name,
      keep_path: keepPath,
    });
    if (response.type !== "skills") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the skill inventory.`);
    }
    set({ inventory: normalise(response.inventory), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.duplicateFailed", { name }),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    set({ pending });
  }
}

/** What a skills.sh package offers; `null` with the reason on failure. */
export async function listSkillPackage(
  pkg: string,
): Promise<{ skills: SkillPackageEntry[] } | { error: ProtoError }> {
  const host = skillsHost();
  if (!host) return { error: clientProto("unsupported", "noHost") };
  try {
    const response = await send({ type: "skills_list_package", host, package: pkg });
    if (response.type !== "skills_package") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a package listing.`);
    }
    return { skills: response.skills };
  } catch (error) {
    return { error: toProtoError(error) };
  }
}

/**
 * Installs skills from a skills.sh package (the daemon runs the skills CLI,
 * or downloads with git when Node.js is missing) and turns them on.
 */
export async function addSkillPackage(
  pkg: string,
  skills: string[],
): Promise<{ skills: SkillSummary[]; tool: SkillPackageTool } | { error: ProtoError }> {
  const host = skillsHost();
  if (!host) return { error: clientProto("unsupported", "noHost") };
  try {
    const response = await send({ type: "skills_add_package", host, package: pkg, skills });
    if (response.type !== "skills_package_added") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the added skills.`);
    }
    await loadSkills({ force: true });
    return { skills: response.skills, tool: response.tool };
  } catch (error) {
    return { error: toProtoError(error) };
  }
}

/**
 * Scans every harness directory; writes nothing. `quiet` skips the error
 * toast; `onError` receives the reason instead, so a caller can show it inline.
 */
export async function previewSkillImport(
  options: { quiet?: boolean; onError?: (error: ProtoError) => void } = {},
): Promise<SkillImportPreview | null> {
  const host = skillsHost();
  if (!host) {
    options.onError?.(clientProto("unsupported", "noHost"));
    return null;
  }
  set({ previewing: true });
  try {
    const response = await send({ type: "skills_import_preview", host });
    if (response.type !== "skills_import_preview") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not an import preview.`);
    }
    set({
      preview: response.preview,
      previewing: false,
    });
    return response.preview;
  } catch (error) {
    const proto = toProtoError(error);
    set({ previewing: false });
    options.onError?.(proto);
    if (options.quiet) return null;
    pushToast({
      title: i18n.t("shell:skills.scanFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("shell:skills.checkDirectories"),
      ]),
      variant: "error",
    });
    return null;
  }
}

/**
 * Imports the selected candidates from the last preview. With `manage`, rein
 * also takes over each matching harness folder so sync keeps it current.
 */
export async function commitSkillImport(
  candidateIds: string[],
  options: { manage?: boolean } = {},
): Promise<boolean> {
  const host = skillsHost();
  if (!host || candidateIds.length === 0) return false;
  try {
    await send({
      type: "skills_import_commit",
      host,
      candidate_ids: candidateIds,
      manage: options.manage ?? false,
    });
    set({ preview: null });
    await loadSkills({ force: true });
    await previewSkillImport({ quiet: true });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.importFailed"),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("shell:skills.rescan")]),
      variant: "error",
    });
    return false;
  }
}

/** Lists the skill folders rein does not manage yet; writes nothing. */
export async function previewManagedSkills(): Promise<SkillManagedPreview | null> {
  const host = skillsHost();
  if (!host) return null;
  try {
    const response = await send({ type: "skills_managed_preview", host });
    if (response.type !== "skills_managed_preview") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a managed preview.`);
    }
    return response.preview;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.scanFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("shell:skills.checkDirectories"),
      ]),
      variant: "error",
    });
    return null;
  }
}

/**
 * Turns managed mode on (with one explicit choice per reviewed folder) or
 * off. A folder without a valid choice is set aside, never deleted. A failed
 * turn-on leaves the mode off; the reload shows anything already set aside.
 */
export async function setSkillsManaged(input: {
  enabled: boolean;
  choices?: SkillManagedChoice[];
}): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  try {
    const response = await send({
      type: "skills_set_managed",
      host,
      enabled: input.enabled,
      choices: input.choices ?? [],
    });
    if (response.type !== "skills") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the skill inventory.`);
    }
    set({ inventory: normalise(response.inventory), checkedAt: Date.now() });
    if (!input.enabled && response.inventory.disabled.length > 0) {
      pushToast({
        title: i18n.t("shell:skills.restoreKept", {
          count: response.inventory.disabled.length,
        }),
        description: i18n.t("shell:skills.restoreKeptBody"),
      });
    }
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t(input.enabled ? "shell:skills.manageFailed" : "shell:skills.unmanageFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    await loadSkills({ force: true });
    return false;
  }
}

/**
 * Settings → Labs → Manage skill folders with rein. Off also turns managed
 * mode off; the daemon puts set-aside folders back.
 */
export async function setManagedSkillsLabs(enabled: boolean): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  set({ pending: { ...state.pending, labs: true } });
  try {
    const response = await send({ type: "skills_set_managed_labs", host, enabled });
    if (response.type !== "skills") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the skill inventory.`);
    }
    set({ inventory: normalise(response.inventory), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t(enabled ? "shell:skills.manageFailed" : "shell:skills.unmanageFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending.labs;
    set({ pending });
  }
}

/** Restores, imports or deletes one skill rein moved aside. */
export async function actOnDisabledSkill(
  entryId: string,
  action: SkillDisabledAction,
  /** A batch reports refusals together, instead of one toast each. */
  onError?: (error: ProtoError) => void,
): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  const name = state.inventory?.disabled.find((entry) => entry.id === entryId)?.name ?? entryId;
  try {
    const response = await send({
      type: "skills_disabled_action",
      host,
      entry_id: entryId,
      action,
    });
    if (response.type !== "skills") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the skill inventory.`);
    }
    set({ inventory: normalise(response.inventory), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (onError) {
      onError(proto);
      return false;
    }
    pushToast({
      title: i18n.t(`shell:skills.disabledFailed.${action}`, { name }),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  }
}

/** Settles one import or sync conflict. */
export async function resolveSkillConflict(
  conflictId: string,
  resolution: SkillConflictResolution,
): Promise<boolean> {
  const host = skillsHost();
  if (!host) return false;
  // The conflict leaves the list once settled; name it before that.
  const name = state.conflicts.find((conflict) => conflict.id === conflictId)?.name ?? conflictId;
  try {
    await send({ type: "skills_resolve_conflict", host, conflict_id: conflictId, resolution });
    set({ conflicts: state.conflicts.filter((conflict) => conflict.id !== conflictId) });
    await loadSkills({ force: true });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.resolveFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:skills.stillOpen")]),
      variant: "error",
    });
    return false;
  }
}

/** Compares two stored versions of one skill by path. */
export async function diffSkill(
  skillId: string,
  fromVersion: string | null,
  toVersion: string | null,
): Promise<SkillDiff | null> {
  const host = skillsHost();
  if (!host) return null;
  try {
    const response = await send({
      type: "skills_diff",
      host,
      skill_id: skillId,
      from_version: fromVersion,
      to_version: toVersion,
    });
    if (response.type !== "skill_diff") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a diff.`);
    }
    set({ diff: response.diff });
    return response.diff;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:skills.compareFailed"),
      description: joinSentences([proto.message, i18n.t("shell:skills.pickVersions")]),
      variant: "error",
    });
    return null;
  }
}

export function clearSkillDiff(): void {
  set({ diff: null });
}

// ---------------------------------------------------------------------------
// Transient daemon events
// ---------------------------------------------------------------------------

let unsubscribe: (() => void) | null = null;
let unsubscribeReady: (() => void) | null = null;
let unsubscribeClient: (() => void) | null = null;

function attach(client: ReturnType<typeof getClient>): void {
  unsubscribe?.();
  unsubscribeReady?.();
  unsubscribe = client.onEvent(({ event }) => applySkillEvent(event));
  // Changes sent while the connection was down are gone. Before the first
  // handshake names the host, the page reads the list once it does.
  unsubscribeReady = client.onReady(() => {
    if (skillsHost()) void loadSkills({ force: true });
  });
}

/**
 * Follows the skills of the computer in front (ADR-115). `sync_status` names
 * no host, so only that computer's own client may be heard.
 */
export function ensureSkillEvents(): void {
  if (unsubscribe) return;
  attach(getClient());
  unsubscribeClient = onClientChange((client) => {
    // An answer still on its way is the other computer's.
    loadRevision += 1;
    set({ ...initialState, bulkReports: state.bulkReports });
    attach(client);
  });
}

export function stopSkillEvents(): void {
  unsubscribe?.();
  unsubscribe = null;
  unsubscribeReady?.();
  unsubscribeReady = null;
  unsubscribeClient?.();
  unsubscribeClient = null;
}

/** Applies one event; exported for tests. */
export function applySkillEvent(event: Event): void {
  if (event.type === "skills_changed") {
    void loadSkills({ force: true });
    return;
  }
  if (event.type === "sync_status") {
    set({ sync: event });
    if (event.conflicts > 0) void loadSkills({ force: true });
    return;
  }
  if (event.type === "skill_folder_kept") {
    // A folder the switch set aside could not go back: say where it went.
    pushToast({
      title: i18n.t("shell:skills.folderKept", { name: event.name }),
      description: i18n.t("shell:skills.folderKeptBody", { path: event.path }),
    });
    void loadSkills({ force: true });
  }
}

/** A scanned folder rein could bring in or take over: not managed, no conflict. */
export function isUnmanagedCandidate(candidate: SkillImportCandidate): boolean {
  return !candidate.managed && !candidate.conflict;
}
