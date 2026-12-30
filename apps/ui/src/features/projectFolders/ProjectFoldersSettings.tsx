import { Tip } from "@/components/ui/tooltip";
import "./projectFolders.css";

import { FolderGit2Icon, FolderIcon, XIcon } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { SuggestInput } from "@/components/ui/autocomplete";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import type { Project, ProjectFolderAccess, ProjectFolderInput } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { tildePath } from "@/lib/format";
import { loadProjectFolders, saveProjectFolders, toInput, useProjectFolders } from "./store";

/**
 * A project's other repositories and folders (ADR-278), in its group under
 * Settings → Projects. Every change is saved at once.
 */
export function ProjectFoldersSettings({
  project,
  client,
  projects,
}: {
  project: Project;
  client: ReinClient;
  /** The computer's projects, offered as folders to add. */
  projects: readonly Project[];
}) {
  const { t } = useTranslation(["settings", "common", "shell"]);
  const view = useProjectFolders(client, project.id);
  const [path, setPath] = useState("");
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const inputId = useId();
  const supported = client.projectFolders;
  const { id, host } = project;

  useEffect(() => {
    if (!supported) return;
    let current = true;
    setFailed(false);
    void loadProjectFolders(client, { id, host }).then((read) => {
      if (current) setFailed(read === null);
    });
    return () => {
      current = false;
    };
  }, [supported, client, id, host]);

  if (!supported) return null;
  if (!view) {
    return failed ? (
      <p className="q-muted">{t("shell:projectFolders.failed")}</p>
    ) : (
      <LoadingState label={t("common:loading")}>
        <SkeletonFields rows={1} />
      </LoadingState>
    );
  }

  const access: ChipOption<ProjectFolderAccess>[] = [
    { value: "read_write", label: t("projectFolders.access.readWrite") },
    { value: "read_only", label: t("projectFolders.access.readOnly") },
  ];
  const listed = new Set([project.path, ...view.folders.map((folder) => folder.path)]);
  const save = async (folders: ProjectFolderInput[]) => {
    setSaving(true);
    const saved = await saveProjectFolders(client, project, view, folders);
    setSaving(false);
    return saved;
  };
  const change = (folderId: string, patch: Partial<ProjectFolderInput>) =>
    void save(
      view.folders.map((folder) =>
        folder.id === folderId ? { ...toInput(folder), ...patch } : toInput(folder),
      ),
    );
  const add = async () => {
    const typed = path.trim();
    if (!typed || saving) return;
    const added = await save([
      ...view.folders.map(toInput),
      { path: typed, access: "read_write", included: true },
    ]);
    if (added) setPath("");
  };

  return (
    <section className="q-pf" aria-label={t("projectFolders.title")}>
      <div className="q-pf-head">
        <div className="t">{t("projectFolders.title")}</div>
        <div className="s">{t("projectFolders.hint")}</div>
      </div>
      {view.folders.length > 0 ? (
        <ul className="q-pf-list">
          {view.folders.map((folder) => {
            const Icon = folder.git ? FolderGit2Icon : FolderIcon;
            return (
              <li key={folder.id} className="q-pf-row">
                <Icon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
                <div className="q-pf-main">
                  <span className="q-pf-name">{folder.name}</span>
                  <span className="q-pf-path q-mono" title={folder.path}>
                    {tildePath(folder.path)}
                  </span>
                  {folder.missing ? (
                    <span className="q-pf-path q-danger">{t("projectFolders.missing")}</span>
                  ) : null}
                </div>
                <div className="q-pf-controls">
                  <ChipSelect<ProjectFolderAccess>
                    label={t("projectFolders.access.label", { name: folder.name })}
                    value={folder.access}
                    options={access}
                    disabled={saving}
                    onChange={(value) => change(folder.id, { access: value })}
                  />
                  <label className="q-pf-include" htmlFor={`${inputId}-${folder.id}`}>
                    {t("projectFolders.include")}
                    <Switch
                      id={`${inputId}-${folder.id}`}
                      checked={folder.included}
                      disabled={saving}
                      aria-label={t("projectFolders.includeLabel", { name: folder.name })}
                      onCheckedChange={(checked) => change(folder.id, { included: checked })}
                    />
                  </label>
                  <Tip label={t("projectFolders.remove", { name: folder.name })}>
                    <button
                      type="button"
                      className="q-ibtn"
                      disabled={saving}
                      aria-label={t("projectFolders.remove", { name: folder.name })}
                      onClick={() =>
                        void save(
                          view.folders.filter((other) => other.id !== folder.id).map(toInput),
                        )
                      }
                    >
                      <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                    </button>
                  </Tip>
                </div>
              </li>
            );
          })}
        </ul>
      ) : null}
      <div className="q-pf-add">
        <SuggestInput
          id={inputId}
          mono
          className="flex-1"
          value={path}
          onValueChange={setPath}
          suggestions={projects
            .filter((other) => !listed.has(other.path))
            .map((other) => ({ value: other.path, label: other.name }))}
          aria-label={t("projectFolders.path")}
          showLabel={t("projectFolders.showProjects")}
          placeholder={t("projectFolders.placeholder")}
          disabled={saving}
        />
        <button
          type="button"
          className="q-btn secondary"
          disabled={saving || !path.trim()}
          onClick={() => void add()}
        >
          {t("common:add")}
        </button>
      </div>
    </section>
  );
}
