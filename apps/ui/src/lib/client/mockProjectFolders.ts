/**
 * The mock daemon's project folders (ADR-278). It keeps the lists and the
 * revision check; whether a folder exists is the real daemon's question.
 */
import type { ProjectFolder, ProjectFoldersRequest, ProjectFoldersView } from "@/gen";

export class MockProjectFolders {
  private readonly views = new Map<string, ProjectFoldersView>();
  private next = 1;

  /** The list after `request`, or `null` for a save made from an old one. */
  answer(request: ProjectFoldersRequest): ProjectFoldersView | null {
    const id = request.project_id;
    const view = this.views.get(id) ?? { project_id: id, revision: 0, folders: [] };
    if (request.type === "get") return view;
    if (request.revision !== view.revision) return null;
    const saved: ProjectFoldersView = {
      project_id: id,
      revision: view.revision + 1,
      folders: request.folders.map((folder): ProjectFolder => {
        const path = folder.path.trim().replace(/^~(?=\/|$)/, "/home/you");
        return {
          id: folder.id ?? `pfd_${this.next++}`,
          path,
          name: folder.name?.trim() || (path.split("/").filter(Boolean).at(-1) ?? path),
          git: view.folders.find((known) => known.id === folder.id)?.git ?? true,
          access: folder.access,
          included: folder.included,
        };
      }),
    };
    this.views.set(id, saved);
    return saved;
  }
}
