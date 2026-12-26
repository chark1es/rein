/**
 * Opens the page a project action serves when the action launches
 * (`"autoOpenPreview": true` in `rein.json`, ADR-262).
 *
 * A dev server takes a moment to listen, so a `localhost` page waits until
 * the thread's computer lists its port and then opens as a clicked
 * `localhost` link does: in the Browser tab, or in the Preview tab, through
 * the tunnel when the thread is on another computer. Any other address opens
 * at once.
 *
 * It never takes the person somewhere: the page opens only while its thread
 * is the one on screen, and the wait ends with the run or after a while.
 */

import { holdServers } from "@/features/servers/serversStore";
import type { ProjectActionRun } from "@/gen";
import { isLocalLink, openLocalLink, serverLink } from "@/lib/browserLinks";
import type { ReinClient } from "@/lib/client/client";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { isPhoneApp } from "@/lib/platform/phoneStart";
import { getClient, getState } from "@/lib/store/appStore";
import { getProjectConfigState, runFailed } from "./store";

/** How long a server may take to listen before its page is left alone. */
export const PREVIEW_WAIT_MS = 120_000;

/** The waits under way, by run, so one run never opens its page twice. */
const waits = new Map<string, () => void>();

/** Whether `run`'s thread is on screen, on the computer it runs on. */
function onScreen(run: ProjectActionRun, client: ReinClient): boolean {
  const { route } = getState().ui;
  return getClient() === client && route.kind === "thread" && route.threadId === run.thread_id;
}

/** Whether the run ended in a way that leaves no page to open. */
function over(run: ProjectActionRun): boolean {
  const latest = getProjectConfigState().runs[run.run_id] ?? run;
  return latest.skipped === "stopped" || runFailed(latest);
}

/** Opens `run`'s page once it is served, when the action asks for that. */
export function openRunPreview(run: ProjectActionRun, client: ReinClient): void {
  const url = run.preview_url;
  const threadId = run.thread_id;
  if (!run.open_preview || !url || !threadId || waits.has(run.run_id)) return;
  if (!onScreen(run, client) || over(run)) return;
  // A page of its own accord would cover the conversation on a phone.
  if (run.trigger !== "manual" && isPhoneApp()) return;
  if (!isLocalLink(url)) {
    // An address off this machine needs no server to come up. Only a person's
    // own click sends them to their browser.
    if (run.trigger === "manual") void openExternalUrl(url);
    return;
  }
  // Demo mode serves nothing, and an older computer cannot say what listens.
  if (client.isMock || !client.localServers) {
    openLocalLink(url);
    return;
  }
  const port = serverLink(url)?.port;
  let release: (() => void) | null = null;
  let ended = false;
  const end = () => {
    if (ended) return;
    ended = true;
    clearTimeout(timer);
    waits.delete(run.run_id);
    release?.();
  };
  const timer = setTimeout(end, PREVIEW_WAIT_MS);
  waits.set(run.run_id, end);
  release = holdServers(client, threadId, (view) => {
    if (ended) return;
    if (over(run)) {
      end();
      return;
    }
    const watched = view.discovery === "on";
    if (watched && !view.servers.some((server) => server.port === port)) return;
    end();
    if (onScreen(run, client)) openLocalLink(url);
  });
  // The list was already known and answered at once.
  if (ended) release();
}

export function resetRunPreviewForTests(): void {
  for (const end of [...waits.values()]) end();
  waits.clear();
}
