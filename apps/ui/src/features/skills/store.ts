/** Imports, edits and sync decisions load with Skills. */
import type {
  HarnessKind,
  HostId,
  ProtoError,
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
} from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import { clientProto, toProtoError } from "@/lib/client/errors";
import { HARNESS_LABELS } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { frontMachine, getState, pushToast } from "@/lib/store/appStore";
import { type OpenedOn, openedOn } from "@/lib/store/openedOn";
import { frontOwner } from "@/lib/store/pageOwner";
import {
  askedHost,
  beginBulkChange,
  loadSkills,
  normalise,
  normaliseSkill,
  reportKey,
  type SkillAction,
  type SkillChangeResult,
  send,
  set,
  skillsHere,
  state,
} from "./inventory";

export {
  applySkillEvent,
  ensureSkillEvents,
  getSkillsState,
  isSkillOn,
  loadSkills,
  reportKey,
  resetSkillsStore,
  type SkillAction,
  type SkillChangeResult,
  type SkillsAction,
  type SkillsState,
  setSkillsRequesterForTests,
  skillNeedsAttention,
  skillsHost,
  stopSkillEvents,
  useSkills,
} from "./inventory";

function toggleFailedTitle(enabled: boolean, skill: string | undefined, harness: string): string {
  if (skill) {
    return i18n.t(enabled ? "library:skills.enableFailed" : "library:skills.disableFailed", {
      skill,
      harness,
    });
  }
  return i18n.t(
    enabled ? "library:skills.enableFailedUnnamed" : "library:skills.disableFailedUnnamed",
    {
      harness,
    },
  );
}

/**
 * {@link skillsHere}, and what became of the request in words. An answer can come once
 * another computer is in front, so what is said then names the one it is about.
 */
function here(host: HostId) {
  const asked = skillsHere(host);
  const machine = frontMachine();
  const computer = machineName(machine, getState().machines[machine]?.name);
  return {
    ...asked,
    tell: (toast: Parameters<typeof pushToast>[0]) => {
      const { description } = toast;
      const on = i18n.t("library:skills.onComputer", { computer });
      pushToast(
        asked.isFront() ? toast : { ...toast, description: joinSentences([on, description]) },
      );
    },
  };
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
  const host = askedHost();
  if (!host) return null;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.addFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("library:skills.checkSkillFile"),
      ]),
      variant: "error",
    });
    return null;
  }
}

/** Replaces a skill's current version from a source. */
export async function updateSkill(skillId: string, source: SkillSource): Promise<boolean> {
  const host = askedHost();
  if (!host) return false;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.updateFailed"),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("library:skills.unchanged")]),
      variant: "error",
    });
    return false;
  }
}

async function requestSkillRemoval(
  host: HostId,
  skillId: string,
  began: OpenedOn | null = null,
): Promise<void> {
  const reply = await send({ type: "skills_remove", host, skill_id: skillId }, began);
  if (reply.type !== "ack") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug
    throw new Error(`Expected ack, got ${reply.type}.`);
  }
}

async function requestSkillSwitch(
  host: HostId,
  skillId: string,
  on: boolean,
  began: OpenedOn | null = null,
): Promise<SkillSummary> {
  const reply = await send({ type: "skills_set_on", host, skill_id: skillId, on }, began);
  if (reply.type !== "skill_added" || reply.skill.id !== skillId) {
    // i18n-ignore-next-line: a reply of the wrong type is a bug
    throw new Error(`Expected the updated skill, got ${reply.type}.`);
  }
  return reply.skill;
}

export function clearSkillReport(): void {
  const host = askedHost();
  if (!host || state.host !== host || !state.bulkReports.has(reportKey(host))) return;
  const bulkReports = new Map(state.bulkReports);
  bulkReports.delete(reportKey(host));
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
  const host = askedHost();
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

  const began = openedOn();
  const { place, current, latest, finish } = beginBulkChange(host);
  const changes = new Map<string, SkillSummary | null>();
  const failures: SkillChangeResult["failures"] = [];
  const queue = rows.values();
  async function worker(target: HostId) {
    for (const { id, name } of queue) {
      if (!current()) return;
      try {
        if (action === "remove") {
          await requestSkillRemoval(target, id, began);
          changes.set(id, null);
        } else {
          changes.set(
            id,
            normaliseSkill(await requestSkillSwitch(target, id, action === "enable", began)),
          );
        }
      } catch (error) {
        failures.push({ id, name, error: toProtoError(error) });
      }
    }
  }

  try {
    await Promise.all(Array.from({ length: Math.min(4, rows.length) }, () => worker(host)));
    if (!latest()) return null;
    const result = { action, succeeded: changes.size, failures };
    const bulkReports = new Map(state.bulkReports);
    if (failures.length) bulkReports.set(place, result);
    else bulkReports.delete(place);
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
    finish();
  }
}

/** Removes the registry row and every rein-managed copy. */
export async function removeSkill(skillId: string): Promise<boolean> {
  const host = askedHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const { set, isHere, tell } = here(host);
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
    if (isHere()) set({ inventory: before });
    tell({
      title: i18n.t("library:skills.removeFailed"),
      description: joinSentences([proto.message, i18n.t("library:skills.stillRegistered")]),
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
  const host = askedHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const { set, isHere, tell } = here(host);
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
    if (!isHere()) return false;
    set({ inventory: replaceSkill(response.skill), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (isHere()) set({ inventory: before });
    const skill = before.skills.find((entry) => entry.id === skillId);
    tell({
      title: toggleFailedTitle(enabled, skill?.name, HARNESS_LABELS[harness]),
      description: joinSentences([proto.message, i18n.t("library:skills.switchBack"), proto.hint]),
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
  const host = askedHost();
  if (!host || state.host !== host || !state.inventory || state.bulkBusy) return false;
  const { set, isHere, tell } = here(host);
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
    if (!isHere()) return false;
    set({ inventory: replaceSkill(skill), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (isHere()) set({ inventory: before });
    const name = before.skills.find((entry) => entry.id === skillId)?.name ?? skillId;
    tell({
      title: i18n.t(on ? "library:skills.turnOnFailed" : "library:skills.turnOffFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:skills.switchBack"), proto.hint]),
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
  const host = askedHost();
  if (!host) return false;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.duplicateFailed", { name }),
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
  const host = askedHost();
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
  const host = askedHost();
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
  const host = askedHost();
  if (!host) {
    options.onError?.(clientProto("unsupported", "noHost"));
    return null;
  }
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.scanFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("library:skills.checkDirectories"),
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
  /** `owner`: whose folders the preview was of (`frontOwner`). No other computer gets this. */
  options: { manage?: boolean; owner?: string } = {},
): Promise<boolean> {
  const host = askedHost();
  if (!host || candidateIds.length === 0) return false;
  if (options.owner !== undefined && options.owner !== frontOwner()) return false;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.importFailed"),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("library:skills.rescan")]),
      variant: "error",
    });
    return false;
  }
}

/** Lists the skill folders rein does not manage yet; writes nothing. */
export async function previewManagedSkills(): Promise<SkillManagedPreview | null> {
  const host = askedHost();
  if (!host) return null;
  const { tell } = here(host);
  try {
    const response = await send({ type: "skills_managed_preview", host });
    if (response.type !== "skills_managed_preview") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a managed preview.`);
    }
    return response.preview;
  } catch (error) {
    const proto = toProtoError(error);
    tell({
      title: i18n.t("library:skills.scanFailed"),
      description: joinSentences([
        proto.message,
        proto.hint ?? i18n.t("library:skills.checkDirectories"),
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
  /** Whose folders the choices are about, as in {@link commitSkillImport}. */
  owner?: string;
}): Promise<boolean> {
  const host = askedHost();
  if (!host) return false;
  if (input.owner !== undefined && input.owner !== frontOwner()) return false;
  const { set, tell } = here(host);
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
      tell({
        title: i18n.t("library:skills.restoreKept", {
          count: response.inventory.disabled.length,
        }),
        description: i18n.t("library:skills.restoreKeptBody"),
      });
    }
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    tell({
      title: i18n.t(
        input.enabled ? "library:skills.manageFailed" : "library:skills.unmanageFailed",
      ),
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
  const host = askedHost();
  if (!host) return false;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t(enabled ? "library:skills.manageFailed" : "library:skills.unmanageFailed"),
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
  const host = askedHost();
  if (!host) return false;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t(`library:skills.disabledFailed.${action}`, { name }),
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
  const host = askedHost();
  if (!host) return false;
  const { set, tell } = here(host);
  // The conflict leaves the list once settled; name it before that.
  const name = state.conflicts.find((conflict) => conflict.id === conflictId)?.name ?? conflictId;
  try {
    await send({ type: "skills_resolve_conflict", host, conflict_id: conflictId, resolution });
    set({ conflicts: state.conflicts.filter((conflict) => conflict.id !== conflictId) });
    await loadSkills({ force: true });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    tell({
      title: i18n.t("library:skills.resolveFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:skills.stillOpen")]),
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
  const host = askedHost();
  if (!host) return null;
  const { set, tell } = here(host);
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
    tell({
      title: i18n.t("library:skills.compareFailed"),
      description: joinSentences([proto.message, i18n.t("library:skills.pickVersions")]),
      variant: "error",
    });
    return null;
  }
}

export function clearSkillDiff(): void {
  set({ diff: null });
}

/** A scanned folder rein could bring in or take over: not managed, no conflict. */
export function isUnmanagedCandidate(candidate: SkillImportCandidate): boolean {
  return !candidate.managed && !candidate.conflict;
}
