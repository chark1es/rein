/**
 * `rein.json` as the computer in front reports it (ADR-147): each folder's
 * file, whether it is approved, its overrides, and the action runs this view
 * has heard of.
 *
 * Every entry remembers the client it was read from. When another computer
 * comes to the front its entries no longer count (they name another
 * daemon's folders), so readers ask again rather than show them.
 *
 * Commands from the file only ever run after the person approved the exact
 * content they were shown: the review sends back the hash it displayed, and
 * the daemon refuses an approval or a run for content that changed since.
 */
import { useEffect } from "react";

import type { ProjectConfigView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { getClient, useApp } from "@/lib/store/appStore";
import { assertStillOn } from "@/lib/store/openedOn";
import { pushToast } from "@/lib/toast";
import {
  type ConfigEntry,
  getProjectConfigState,
  resetProjectRunsForTests,
  set,
  useProjectConfigState,
} from "./runs";

export {
  type ConfigEntry,
  closeReview,
  getProjectConfigState,
  openReview,
  putRun,
  type Reviewing,
  reconcileRuns,
  runFailed,
  runsMark,
  set,
  useProjectConfigState,
} from "./runs";

/** A number per client, so two computers' folders never share an entry. */
const clientIds = new WeakMap<ReinClient, number>();
let nextClientId = 1;

function clientId(client: ReinClient): number {
  let id = clientIds.get(client);
  if (id === undefined) {
    id = nextClientId++;
    clientIds.set(client, id);
  }
  return id;
}

/**
 * The entry for `path` on `host` as read through `client`: two computers can
 * have the same host id (the same WSL distro) and the same folder, so the
 * computer is part of the key (ADR-159).
 */
export function configKey(host: string, path: string, client: ReinClient = getClient()): string {
  return `${clientId(client)}\u0000${host}\u0000${path}`;
}

/** The host and folder an entry's key names. */
export function configKeyParts(key: string): { host: string; path: string } | null {
  const [, host, path] = key.split("\u0000");
  return host && path ? { host, path } : null;
}

/** Whether the daemon in front reads `rein.json` at all. */
export function projectConfigSupported(client: ReinClient = getClient()): boolean {
  return client.projectConfig;
}

/** Bumped on every write to a key, so a read that a newer answer overtook is dropped. */
const written = new Map<string, number>();

function bump(key: string): number {
  const next = (written.get(key) ?? 0) + 1;
  written.set(key, next);
  return next;
}

function putEntry(host: string, path: string, entry: ConfigEntry): void {
  const key = configKey(host, path, entry.client);
  bump(key);
  set((current) => ({ entries: { ...current.entries, [key]: entry } }));
}

/** Keeps a view the daemon answered with; for this feature's lazily loaded parts. */
export function putView(
  view: ProjectConfigView,
  client: ReinClient,
  asked?: string,
  /** The computer that answered; the connection can lead to another one by now. */
  computer = client.computer,
): void {
  const entry = { view, loading: false, error: null, client, computer };
  bump(configKey(view.host, view.path, client));
  if (asked) bump(configKey(view.host, asked, client));
  set((current) => {
    const entries = { ...current.entries, [configKey(view.host, view.path, client)]: entry };
    // The daemon answers with the canonical folder; keep the asked one too.
    if (asked && asked !== view.path) entries[configKey(view.host, asked, client)] = entry;
    return { entries };
  });
}

/** Reads in flight, per client and folder, so views asking together share one. */
const reading = new WeakMap<ReinClient, Map<string, Promise<void>>>();

/**
 * Reads `path`'s `rein.json` from the computer in front. What it showed
 * before stays while the read runs, so a menu does not flicker.
 */
export function loadProjectConfig(
  host: string,
  path: string,
  client: ReinClient = getClient(),
): Promise<void> {
  if (!client.projectConfig) return Promise.resolve();
  const key = configKey(host, path, client);
  let inFlight = reading.get(client);
  if (!inFlight) {
    inFlight = new Map();
    reading.set(client, inFlight);
  }
  const { computer } = client;
  // By the computer too: what was asked of the one before it is no answer for this one.
  const flight = `${computer}\u0000${key}`;
  const running = inFlight.get(flight);
  if (running) return running;
  const flights = inFlight;
  const previous = getProjectConfigState().entries[key];
  const isSame = previous?.client === client && previous.computer === computer;
  const kept = isSame ? previous.view : null;
  putEntry(host, path, { view: kept, loading: true, error: null, client, computer });
  const mine = written.get(key);
  const read = (async () => {
    try {
      const reply = await client.request({ type: "get_project_config", host, path }, { computer });
      // An approval or an override saved meanwhile answered with newer state.
      if (written.get(key) === mine) {
        putView(reply.view, client, path, computer || client.computer);
      }
    } catch (error) {
      if (written.get(key) === mine) {
        const failed = { view: kept, loading: false, error: toProtoError(error) };
        putEntry(host, path, { ...failed, client, computer });
      }
    } finally {
      flights.delete(flight);
    }
  })();
  flights.set(flight, read);
  return read;
}

/**
 * `path`'s entry when it was read from the computer in front. `null` while
 * the daemon cannot say (older, or offline).
 *
 * The file can appear, change or go at any time, so the entry is read again
 * whenever it may be stale: on first use, whenever `refreshKey` changes (the
 * thread showing it becomes active), and on every reconnect.
 */
export function useProjectConfig(
  host: string | null,
  path: string | null,
  refreshKey: string | null = null,
  /** Another computer's client (Settings, ADR-159); the one in front otherwise. */
  on: ReinClient | null = null,
): ConfigEntry | null {
  const frontOnline = useApp((app) => app.connection.status === "online");
  const client = on ?? getClient();
  // A computer Settings shows is online, or it would have no section.
  const online = on !== null || frontOnline;
  const supported = online && client.projectConfig;
  const entry = useProjectConfigState((current) =>
    host && path ? current.entries[configKey(host, path, client)] : undefined,
  );
  // At a plain address another computer can answer with the next connection. What the one
  // before it said is not shown, so nothing of it can be pressed.
  const computer = useApp(() => client.computer);
  const current = entry?.client === client && entry.computer === computer ? entry : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `client` and `refreshKey` are triggers
  useEffect(() => {
    if (supported && host && path) void loadProjectConfig(host, path, client);
  }, [supported, client, computer, host, path, refreshKey]);
  return current;
}

/**
 * Whether the file names worktree commands this computer has not approved
 * (ADR-280). An approval of the file from an app that does not know them does
 * not cover them, so the review is offered again.
 */
export function worktreeCommandsPending(view: ProjectConfigView): boolean {
  const config = view.config;
  if (!config?.worktree_create && !config?.worktree_remove) return false;
  return !view.worktree_commands_approved;
}

/** Says a refused request in a toast, in the daemon's words. */
export function failure(error: unknown): void {
  const words = errorWords(toProtoError(error));
  pushToast({
    variant: "error",
    title: words.message,
    ...(words.hint ? { description: words.hint } : {}),
  });
}

/** Withdraws this computer's approval of the project's file. */
export async function revokeProjectConfig(
  view: ProjectConfigView,
  client: ReinClient = getClient(),
  computer = client.computer,
): Promise<void> {
  try {
    assertStillOn({ client, computer });
    const reply = await client.request(
      { type: "set_project_config_trust", host: view.host, path: view.path, hash: null },
      { computer },
    );
    putView(reply.view, client, undefined, computer);
  } catch (error) {
    failure(error);
  }
}

export function resetProjectConfigForTests(): void {
  written.clear();
  resetProjectRunsForTests();
}
