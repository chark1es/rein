/**
 * Each project's other repositories and folders (ADR-278), as the computer
 * that owns the project last said. Kept per client, so another computer's
 * project with the same id never shows these.
 */
import { useSyncExternalStore } from "react";

import type { ProjectFolder, ProjectFolderInput, ProjectFoldersView, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";

/** The project a list belongs to, on its own computer. */
export type FolderProject = { id: string; host: string };

let views = new WeakMap<ReinClient, Map<string, ProjectFoldersView>>();
let version = 0;
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function put(client: ReinClient, view: ProjectFoldersView): void {
  const known = views.get(client) ?? new Map<string, ProjectFoldersView>();
  // An answer that was overtaken by a newer save says nothing.
  if ((known.get(view.project_id)?.revision ?? 0) > view.revision) return;
  known.set(view.project_id, view);
  views.set(client, known);
  version += 1;
  for (const listener of [...listeners]) listener();
}

function viewOf(client: ReinClient | null, id: string | undefined): ProjectFoldersView | null {
  return (client && id !== undefined && views.get(client)?.get(id)) || null;
}

export function resetProjectFoldersForTests(): void {
  views = new WeakMap();
}

async function answer(client: ReinClient, request: object): Promise<ProjectFoldersView> {
  const response = (await client.request({
    type: "project_folders",
    request,
  } as never)) as unknown as ResponseBody;
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
  if (response.type !== "project_folders") throw new Error(`Unexpected answer ${response.type}.`);
  put(client, response.view);
  return response.view;
}

function failed(error: unknown): null {
  const { message, hint } = errorWords(toProtoError(error));
  pushToast({
    variant: "error",
    title: i18n.t("shell:projectFolders.failed"),
    description: hint ? `${message}. ${hint}` : message,
  });
  return null;
}

/** Reads a project's list again. `null`, and a notice, when it cannot be read. */
export async function loadProjectFolders(
  client: ReinClient,
  project: FolderProject,
): Promise<ProjectFoldersView | null> {
  try {
    return await answer(client, { type: "get", host: project.host, project_id: project.id });
  } catch (error) {
    return failed(error);
  }
}

/**
 * Saves a whole list made from `from`. When the save is refused the list is
 * read again, so what shows is what the computer keeps.
 */
export async function saveProjectFolders(
  client: ReinClient,
  project: FolderProject,
  from: ProjectFoldersView,
  folders: ProjectFolderInput[],
): Promise<boolean> {
  try {
    await answer(client, {
      type: "set",
      host: project.host,
      project_id: project.id,
      revision: from.revision,
      folders,
    });
    return true;
  } catch (error) {
    failed(error);
    await answer(client, { type: "get", host: project.host, project_id: project.id }).catch(
      () => undefined,
    );
    return false;
  }
}

/** A project's list as last read; `null` until then. */
export function useProjectFolders(
  client: ReinClient | null,
  id: string | undefined,
): ProjectFoldersView | null {
  useSyncExternalStore(
    subscribe,
    () => version,
    () => version,
  );
  return viewOf(client, id);
}

/** A listed folder as a save sends it back. */
export function toInput(folder: ProjectFolder): ProjectFolderInput {
  return {
    id: folder.id,
    path: folder.path,
    name: folder.name,
    access: folder.access,
    included: folder.included,
  };
}

/** What the person changed on this draft, by folder id. */
export type FolderChoice = Readonly<Record<string, boolean>>;

/** Whether a new worktree thread gets `folder`. One that is gone never. */
export function takesPart(folder: ProjectFolder, choice: FolderChoice): boolean {
  return !folder.missing && (choice[folder.id] ?? folder.included);
}
