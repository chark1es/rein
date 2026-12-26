import "./projectFolders.css";

import { FoldersIcon } from "lucide-react";
import { type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { Checkbox } from "@/components/ui/checkbox";
import {
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { WorktreeRequest } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { tildePath } from "@/lib/format";
import {
  type FolderChoice,
  type FolderProject,
  loadProjectFolders,
  takesPart,
  useProjectFolders,
} from "./store";

/**
 * Which of the project's other folders a new worktree thread gets (ADR-261).
 *
 * `control` is the picker, for a project that has any. `request` is what the
 * start sends: `null` when the list could not be read, so a start never
 * leaves a folder out without saying so.
 */
export function useDraftFolders({
  client,
  project,
  worktree,
  disabled,
}: {
  client: ReinClient | null;
  /** The project the draft starts in; none for a chat or an unlisted folder. */
  project: FolderProject | undefined;
  /** The draft starts in a new worktree. */
  worktree: boolean;
  disabled: boolean;
}): { control: ReactNode; request: () => Promise<WorktreeRequest | null> } {
  const { t } = useTranslation("dialogs");
  const [choice, setChoice] = useState<{ project: string; folders: FolderChoice }>({
    project: "",
    folders: {},
  });
  const ownId = useId();
  const supported = client?.projectFolders === true;
  const id = project?.id;
  const host = project?.host;
  const view = useProjectFolders(client, id);
  // A choice is for one project's draft; another project starts over.
  const chosen = choice.project === id ? choice.folders : {};

  useEffect(() => {
    if (!worktree || !supported || !client || id === undefined || host === undefined) return;
    void loadProjectFolders(client, { id, host });
  }, [worktree, supported, client, id, host]);

  const request = async (): Promise<WorktreeRequest | null> => {
    // An older daemon reads only the plain form.
    if (!supported || !client || id === undefined || host === undefined) return true;
    const known = view ?? (await loadProjectFolders(client, { id, host }));
    if (!known) return null;
    const folders = known.folders
      .filter((folder) => takesPart(folder, chosen))
      .map((folder) => folder.id);
    return folders.length > 0 ? { folders } : true;
  };

  if (!worktree || !supported || !view || view.folders.length === 0 || id === undefined) {
    return { control: null, request };
  }

  const count = view.folders.filter((folder) => takesPart(folder, chosen)).length;
  const control = (
    <Popover
      onOpenChange={(open) => {
        // A folder may have gone, or a refused start named an old one.
        if (open && client && host !== undefined) void loadProjectFolders(client, { id, host });
      }}
    >
      <PopoverTrigger className="q-model" disabled={disabled}>
        <FoldersIcon className="q-icon s14 shrink-0 text-fg-3" strokeWidth={1.5} aria-hidden />
        <span className="min-w-0 truncate">
          {t("newThread.folders.trigger", { chosen: count, total: view.folders.length })}
        </span>
      </PopoverTrigger>
      <PopoverContent side="top" align="start">
        <PopoverTitle>{t("newThread.folders.title")}</PopoverTitle>
        <PopoverDescription>{t("newThread.folders.hint")}</PopoverDescription>
        <div className="mt-2">
          {view.folders.map((folder) => {
            const inputId = `${ownId}-${folder.id}`;
            const how = folder.missing
              ? t("newThread.folders.missing")
              : folder.access === "read_only"
                ? t("newThread.folders.readOnly")
                : folder.git
                  ? t("newThread.folders.worktree")
                  : t("newThread.folders.inPlace");
            return (
              <label
                key={folder.id}
                htmlFor={inputId}
                className="q-pf-choice"
                data-off={folder.missing ? "" : undefined}
              >
                <Checkbox
                  id={inputId}
                  className="mt-0.5"
                  checked={takesPart(folder, chosen)}
                  disabled={disabled || folder.missing === true}
                  aria-label={folder.name}
                  onCheckedChange={(checked) =>
                    setChoice({
                      project: id,
                      folders: { ...chosen, [folder.id]: checked === true },
                    })
                  }
                />
                <span className="q-pf-main">
                  <span className="q-pf-name">{folder.name}</span>
                  <span className="q-pf-path q-mono">{tildePath(folder.path)}</span>
                  <span className="q-pf-path">{how}</span>
                </span>
              </label>
            );
          })}
        </div>
      </PopoverContent>
    </Popover>
  );
  return { control, request };
}
