/** The sidebar reads the skills list and filters it by name before Skills opens. */
import { useSyncExternalStore } from "react";
import type {
  ClientRequest,
  Event,
  HostId,
  ProtoError,
  ResponseBody,
  SkillConflict,
  SkillDiff,
  SkillImportPreview,
  SkillInventory,
  SkillSummary,
  SkillSyncStatus,
} from "@/gen";
import { clientProto, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, getState, onClientChange, pushToast } from "@/lib/store/appStore";
import { assertStillOn, type OpenedOn, openedOn } from "@/lib/store/openedOn";
import { frontOwner, isRetired, onOwnerRetired, ownedKey } from "@/lib/store/pageOwner";

export type SkillAction = "enable" | "disable" | "remove";
export type SkillChangeResult = {
  action: SkillAction;
  succeeded: number;
  failures: { id: string; name: string; error: ProtoError }[];
};

export type SkillsState = {
  host: HostId | null;
  bulkBusy: boolean;
  /** Unresolved refusals, by {@link reportKey}. They survive leaving Skills and switching computers. */
  bulkReports: ReadonlyMap<string, SkillChangeResult>;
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

export let state: SkillsState = initialState;
let loadRevision = 0;
let refreshAfterBulk = false;
// A computer switch invalidates the inventory load, but requests already
// sent can still fail. Only the latest batch on that computer may report.
const bulkRevisions = new Map<string, number>();
/** Grows as another computer comes to the front: what was asked of the last one is not this one's. */
let computers = 0;
/**
 * Whose `state` is, the reports aside. Two computers can have the same host name, and
 * the sidebar and Settings read the list before Skills follows the connection, so
 * every use of it asks.
 */
let boundTo: string | null = null;
let blank = initialState;
const listeners = new Set<() => void>();

export function set(patch: Partial<SkillsState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

/** Starts over once another computer is in front, or `anew` for a new connection. */
function follow(anew = false): void {
  const owner = frontOwner();
  if (!anew && boundTo === owner) return;
  const isFirst = boundTo === null && !anew;
  boundTo = owner;
  if (isFirst) return;
  // An answer still on its way is the other computer's.
  loadRevision += 1;
  computers += 1;
  set({ ...initialState, bulkReports: state.bulkReports });
}

/** What may be shown now: nothing of another computer, until its own list is read. */
function shown(): SkillsState {
  if (boundTo === null || boundTo === frontOwner()) return state;
  if (blank.bulkReports !== state.bulkReports) {
    blank = { ...initialState, bulkReports: state.bulkReports };
  }
  return blank;
}

/** Whose a report is: two computers can have the same host name, and the same skills. */
export const reportKey = (host: HostId): string => ownedKey(frontOwner(), host);

onOwnerRetired(() => {
  const left = [...state.bulkReports].filter(([key]) => !isRetired(key));
  if (left.length < state.bulkReports.size) set({ bulkReports: new Map(left) });
});

/** For a request: writes to the store only while the computer it was asked of is in front. */
export function skillsHere(host: HostId): {
  set: typeof set;
  isHere: () => boolean;
  isFront: () => boolean;
} {
  const from = computers;
  const owner = frontOwner();
  const isFront = () => from === computers && owner === frontOwner();
  return {
    set: (patch) => {
      if (isFront()) set(patch);
    },
    isHere: () => isFront() && state.host === host,
    /** The same computer is in front, whatever is listed of it. */
    isFront,
  };
}

export function getSkillsState(): SkillsState {
  return shown();
}

type SkillsRequest = Extract<ClientRequest, { type: `skills_${string}` }>;

/** Test seam: answer `skills_*` requests without a socket. */
let sendImpl: ((request: SkillsRequest) => Promise<ResponseBody>) | null = null;

export function setSkillsRequesterForTests(
  next: ((request: SkillsRequest) => Promise<ResponseBody>) | null,
): void {
  sendImpl = next;
}

/**
 * Sends to the computer in front, or for work of several requests to the one it `began`
 * with ({@link openedOn}). No other one that answers by then gets it.
 */
export async function send(
  request: SkillsRequest,
  began: OpenedOn | null = null,
): Promise<ResponseBody> {
  if (sendImpl) return sendImpl(request);
  const on = began ?? openedOn();
  // `getClient` says why there is none.
  if (!on) return (await getClient().request(request as never)) as unknown as ResponseBody;
  assertStillOn(on);
  const { client, computer } = on;
  return (await client.request(request as never, { computer })) as unknown as ResponseBody;
}

export function resetSkillsStore(): void {
  loadRevision++;
  bulkRevisions.clear();
  boundTo = null;
  state = initialState;
  for (const listener of listeners) listener();
}

export function useSkills<T>(selector: (value: SkillsState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(shown()),
    () => selector(shown()),
  );
}

/** The host id the daemon reports for its own machine. */
export function skillsHost(): HostId | null {
  return getState().localHostId;
}

/** The same for a request, once `state` is that computer's. Never in a render. */
export function askedHost(): HostId | null {
  follow();
  return skillsHost();
}

/**
 * Fills the fields an older daemon leaves out (before managed mode, ADR-076,
 * and before one switch per skill, ADR-130), so the page can read them
 * without guarding each one.
 */
export function normalise(inventory: SkillInventory): SkillInventory {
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

export function normaliseSkill(skill: SkillSummary): SkillSummary {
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

/** Loads the inventory and unresolved conflicts. */
export async function loadSkills(options: { force?: boolean } = {}): Promise<void> {
  const host = askedHost();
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

/** A bulk edit supersedes the list read in flight. Replay any refresh after it. */
export function beginBulkChange(host: HostId) {
  const revision = ++loadRevision;
  const place = reportKey(host);
  bulkRevisions.set(place, revision);
  refreshAfterBulk = state.refreshing;
  set({ bulkBusy: true, refreshing: false });
  // By the computer as well: the next change goes to the one in front by then.
  const current = () =>
    revision === loadRevision && host === skillsHost() && place === reportKey(host);
  return {
    /** Where its report goes, whichever computer is in front by then. */
    place,
    current,
    /** Not once its computer has gone: nothing drops what is reported after that. */
    latest: () => bulkRevisions.get(place) === revision && !isRetired(place),
    finish() {
      if (bulkRevisions.get(place) === revision) bulkRevisions.delete(place);
      if (revision === loadRevision) {
        set({ bulkBusy: false });
        if (refreshAfterBulk && current()) void loadSkills({ force: true });
      }
    },
  };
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
  let answered = client.computer;
  unsubscribeReady = client.onReady(() => {
    // Another computer took its place at the same address: as with one in front.
    if (answered && client.computer !== answered) follow(true);
    answered = client.computer;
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
    follow(true);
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
