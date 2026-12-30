/**
 * Where the composer's menus get their rows beyond files: the harness's own
 * commands and skills for `/`, and the workspace's open pull requests for `#`
 * (ADR-119). Each read is cached for a short while so reopening a menu is
 * instant, and concurrent opens share one request.
 */
import { useEffect, useState } from "react";
import { goalCommandRow } from "@/features/goals/goals";
import type { ForgePrSummary, GoalSupport, HarnessCommand, HarnessKind, HostId } from "@/gen";
import { setBounded } from "@/lib/boundedMap";
import { i18n } from "@/lib/i18n";
import { getClient, threadTarget } from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";
import { dropWithOwner, frontOwner, isRetired, ownedKey, pageOwner } from "@/lib/store/pageOwner";

const COMMANDS_TTL_MS = 30_000;
const PULLS_TTL_MS = 60_000;

/** The harness a composer sends to, and where. */
export type CommandTarget = {
  host: HostId;
  harness: HarnessKind;
  agentId: string | null;
  workspace: string | null;
  threadId: string | null;
};

type Cached<T> = { at: number; value: T } | { at: number; pending: Promise<T> };

/** What one `list_harness_commands` answered: the rows and goal support (ADR-144). */
export type HarnessCommandList = { commands: HarnessCommand[]; goals: GoalSupport | null };

const commandCache = new Map<string, Cached<HarnessCommandList>>();
const pullCache = new Map<string, Cached<ForgePrSummary[]>>();
dropWithOwner(commandCache);
dropWithOwner(pullCache);

/** Harness command lists and pull request lists kept, per cache. */
export const MENU_CACHE_MAX = 32;

/** By computer too: two can have the same host name, and the same folder on it. */
function commandKey(target: CommandTarget): string {
  const { machine } = splitThreadId(target.threadId ?? "");
  return ownedKey(
    machine === null ? frontOwner() : pageOwner(machine),
    target.host,
    target.harness,
    target.agentId,
    target.workspace,
    target.threadId,
  );
}

const pullKey = (workspace: string): string => ownedKey(frontOwner(), workspace);

async function readCached<T>(
  cache: Map<string, Cached<T>>,
  key: string,
  ttl: number,
  load: () => Promise<T>,
): Promise<T> {
  const hit = cache.get(key);
  if (hit && "value" in hit && Date.now() - hit.at < ttl) return hit.value;
  if (hit && "pending" in hit) return hit.pending;
  const pending = load();
  setBounded(cache, key, { at: Date.now(), pending }, MENU_CACHE_MAX);
  try {
    const value = await pending;
    if (!isRetired(key)) setBounded(cache, key, { at: Date.now(), value }, MENU_CACHE_MAX);
    return value;
  } catch (error) {
    cache.delete(key);
    throw error;
  }
}

function cachedValue<T>(cache: Map<string, Cached<T>>, key: string): T | null {
  const hit = cache.get(key);
  return hit && "value" in hit ? hit.value : null;
}

/**
 * Asks the daemon what the harness offers. A daemon from before the request
 * (it answers `not_implemented`) or a harness that reports nothing lists
 * nothing: the menu never makes commands up.
 */
export async function loadHarnessCommands(target: CommandTarget): Promise<HarnessCommand[]> {
  return (await loadHarnessCommandList(target)).commands;
}

/**
 * The harness's commands and whether it takes `/goal` here. A daemon from
 * before goals answers no `goals`, so `/goal` stays hidden (ADR-144).
 *
 * A thread's list comes from the thread's own computer, under the id that
 * computer knows it by: a thread on another computer is not on the one in
 * front. A computer that cannot be reached throws, so a caller can tell "no
 * goals here" from "could not ask".
 */
export async function loadHarnessCommandList(target: CommandTarget): Promise<HarnessCommandList> {
  return readCached(commandCache, commandKey(target), COMMANDS_TTL_MS, async () => {
    const owner = target.threadId ? threadTarget(target.threadId) : null;
    const client = owner ? owner.client : getClient();
    if (!client) throw new Error(i18n.t("shell:errors.notConnected.message"));
    const response = await client.request({
      type: "list_harness_commands",
      host: target.host,
      harness: target.harness,
      ...(target.agentId ? { agent_id: target.agentId } : {}),
      ...(target.workspace ? { workspace_path: target.workspace } : {}),
      ...(owner ? { thread_id: owner.threadId } : {}),
    });
    return response.type === "harness_commands"
      ? { commands: response.commands, goals: response.goals ?? null }
      : { commands: [], goals: null };
  });
}

/**
 * Whether the computer said goals work for `target`, from the list already
 * read (ADR-144): `true` or `false`, or `null` when no list is cached yet.
 */
export function cachedGoalSupport(target: CommandTarget): boolean | null {
  const list = cachedValue(commandCache, commandKey(target));
  return list ? list.goals !== null : null;
}

/**
 * `cachedGoalSupport` for a render. The cache fills without a render of its
 * own, so the next render must read it again; a hook always runs, where a
 * plain call in a component the React Compiler memoises (ADR-215) would be
 * cached on `target` and miss the answer.
 */
export function useCachedGoalSupport(target: CommandTarget): boolean | null {
  return cachedGoalSupport(target);
}

export type SourceState<T> = { items: T; loading: boolean };

/** A command list's rows: the harness's own, and rein's (`/goal`, ADR-144). */
export type CommandRows = { harness: HarnessCommand[]; rein: HarnessCommand[] };

const NO_ROWS: CommandRows = { harness: [], rein: [] };

/** The harness's commands while `enabled` (the `/` menu is open). */
export function useHarnessCommands(
  target: CommandTarget | null,
  enabled: boolean,
): SourceState<HarnessCommand[]> & { rein: HarnessCommand[] } {
  const key = target ? commandKey(target) : null;
  const [state, setState] = useState<{ key: string | null; rows: CommandRows }>(() => ({
    key,
    rows: key ? commandRows(cachedValue(commandCache, key), target) : NO_ROWS,
  }));
  const [loading, setLoading] = useState(false);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `key` stands for `target`.
  useEffect(() => {
    if (!enabled || !target || !key) return;
    let live = true;
    const cached = cachedValue(commandCache, key);
    if (cached) setState({ key, rows: commandRows(cached, target) });
    setLoading(cached === null);
    loadHarnessCommandList(target)
      .then((list) => {
        if (live) setState({ key, rows: commandRows(list, target) });
      })
      .catch(() => {
        if (live) setState({ key, rows: NO_ROWS });
      })
      .finally(() => {
        if (live) setLoading(false);
      });
    return () => {
      live = false;
    };
  }, [enabled, key]);
  const rows = state.key === key ? state.rows : NO_ROWS;
  return { items: rows.harness, rein: rows.rein, loading: enabled && loading };
}

/**
 * The rows a list shows (ADR-144). rein's `/goal` is offered only in an open
 * thread whose computer says goals work there: a new thread has nothing to
 * set it on, and sending it there would reach the agent as words. A
 * harness's own `/goal` row (an older computer's, or a project command named
 * `goal`) is never listed: choosing it would not set rein's goal.
 */
export function commandRows(
  list: HarnessCommandList | null,
  target: CommandTarget | null,
): CommandRows {
  if (!list) return NO_ROWS;
  const harness = list.commands.filter((command) => command.invocation !== "/goal");
  const rein = list.goals && target?.threadId ? [goalCommandRow()] : [];
  return { harness, rein };
}

/** The workspace's open pull requests, from the forge account its remote uses. */
export async function loadWorkspacePulls(workspace: string): Promise<ForgePrSummary[]> {
  return readCached(pullCache, pullKey(workspace), PULLS_TTL_MS, async () => {
    const client = getClient();
    const detected = await client.request({ type: "forge_detect_repo", workspace });
    if (detected.type !== "forge_repos" || detected.repos.length === 0) return [];
    const remote =
      detected.repos.find((candidate) => candidate.remote === "origin") ?? detected.repos[0];
    if (!remote) return [];
    const listed = await client.request({
      type: "forge_list_prs",
      account_id: null,
      repo: remote.repo,
      filter: { type: "open" },
      page: 1,
    });
    return listed.type === "forge_prs" ? listed.prs : [];
  });
}

/** Open pull requests while `enabled` (the `#` menu is open). */
export function useWorkspacePulls(
  workspace: string | null,
  enabled: boolean,
): SourceState<ForgePrSummary[]> & { error: string | null } {
  const key = workspace ? pullKey(workspace) : null;
  const [state, setState] = useState<{
    key: string | null;
    items: ForgePrSummary[];
    error: string | null;
  }>(() => ({
    key,
    items: key ? (cachedValue(pullCache, key) ?? []) : [],
    error: null,
  }));
  const [loading, setLoading] = useState(false);
  useEffect(() => {
    if (!enabled || !workspace || !key) return;
    let live = true;
    const cached = cachedValue(pullCache, key);
    if (cached) setState({ key, items: cached, error: null });
    setLoading(cached === null);
    loadWorkspacePulls(workspace)
      .then((items) => {
        if (live) setState({ key, items, error: null });
      })
      .catch((error: unknown) => {
        if (live) {
          setState({
            key,
            items: [],
            error: error instanceof Error ? error.message : String(error),
          });
        }
      })
      .finally(() => {
        if (live) setLoading(false);
      });
    return () => {
      live = false;
    };
  }, [enabled, workspace, key]);
  const current = state.key === key;
  return {
    items: current ? state.items : [],
    error: current ? state.error : null,
    loading: enabled && loading,
  };
}

/** Entries held; for tests. */
export function menuCacheSizes(): { commands: number; pulls: number } {
  return { commands: commandCache.size, pulls: pullCache.size };
}

/** Test hook. */
export function resetMenuSourceCaches(): void {
  commandCache.clear();
  pullCache.clear();
}
