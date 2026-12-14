import "./projectConfig.css";

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import type {
  Project,
  ProjectConfigDefaults,
  ProjectConfigOverrides,
  ProjectConfigView,
  ProjectSettingSource,
  WorktreeSubmodules,
} from "@/gen";
import { tildePath } from "@/lib/format";
import { getClient, useApp } from "@/lib/store/appStore";
import { useProjects } from "../projects/store";
import {
  failure,
  getProjectConfigState,
  loadProjectConfig,
  openReview,
  putView,
  revokeProjectConfig,
  set,
  useProjectConfig,
  useProjectConfigState,
} from "./store";

/** Replaces the project's overrides on its computer. */
export async function saveProjectOverrides(
  view: ProjectConfigView,
  overrides: ProjectConfigOverrides,
): Promise<boolean> {
  const client = getClient();
  try {
    const reply = await client.request({
      type: "set_project_config_overrides",
      host: view.host,
      path: view.path,
      overrides,
    });
    putView(reply.view, client);
    return true;
  } catch (error) {
    failure(error);
    return false;
  }
}

/** This computer's settings for every project, read once per computer. */
export function useProjectConfigDefaults(host: string | null): ProjectConfigDefaults | null {
  const online = useApp((app) => app.connection.status === "online");
  const client = getClient();
  const defaults = useProjectConfigState((current) => current.defaults);
  const current = defaults && defaults.client === client ? defaults.value : null;
  const missing = current === null;
  useEffect(() => {
    if (!online || !host || !missing || !client.projectConfig) return;
    void client
      .request({ type: "get_project_config_defaults", host })
      .then((reply) => set({ defaults: { value: reply.defaults, client } }))
      .catch(() => undefined);
  }, [online, host, missing, client]);
  return current;
}

export async function saveProjectConfigDefaults(
  host: string,
  defaults: ProjectConfigDefaults,
): Promise<void> {
  const client = getClient();
  try {
    const reply = await client.request({ type: "set_project_config_defaults", host, defaults });
    set({ defaults: { value: reply.defaults, client } });
    // Every resolved setting may have moved: read each folder again.
    for (const [key, entry] of Object.entries(getProjectConfigState().entries)) {
      if (entry.client !== client) continue;
      const [entryHost, path] = key.split("\u0000");
      if (entryHost && path) void loadProjectConfig(entryHost, path);
    }
  } catch (error) {
    failure(error);
  }
}

type SubmoduleChoice = WorktreeSubmodules | "inherit";

const MODES: WorktreeSubmodules[] = ["recursive", "top_level", "none"];

function useSourceWords() {
  const { t } = useTranslation("settings");
  return (source: ProjectSettingSource) => t(`projectConfig.source.${source}`);
}

/** How the file stands on this computer, in words and a tone. */
function TrustStatus({ view }: { view: ProjectConfigView }) {
  const { t } = useTranslation("settings");
  if (!view.present)
    return (
      <span className="q-pc-status">
        {view.has_approvals
          ? `${t("projectConfig.status.none")} · ${t("projectConfig.status.olderApproved")}`
          : t("projectConfig.status.none")}
      </span>
    );
  if (view.error)
    return <span className="q-pc-status danger">{t("projectConfig.status.unreadable")}</span>;
  if (view.trust === "trusted")
    return (
      <span className="q-pc-status">
        {t("projectConfig.status.trusted", { count: view.config?.actions.length ?? 0 })}
      </span>
    );
  if (view.trust === "changed")
    return <span className="q-pc-status warn">{t("projectConfig.status.changed")}</span>;
  return <span className="q-pc-status warn">{t("projectConfig.status.untrusted")}</span>;
}

function ProjectGroup({ project }: { project: Project }) {
  const { t } = useTranslation(["settings", "common"]);
  const sourceWords = useSourceWords();
  const entry = useProjectConfig(project.host, project.path);
  const view = entry?.view ?? null;
  const [branch, setBranch] = useState("");
  const [saving, setSaving] = useState(false);
  const savedBranch = view?.overrides.base_branch ?? "";

  useEffect(() => {
    setBranch(savedBranch);
  }, [savedBranch]);

  const id = `pc-${project.id}`;
  const inheritedBranch = (() => {
    if (!view) return "";
    // What applies without this project's own value.
    const fromFile = view.config?.base_branch;
    return fromFile
      ? t("projectConfig.baseBranch.fromFile", { branch: fromFile })
      : t("projectConfig.baseBranch.remoteDefault");
  })();
  const inheritedSubmodules = (() => {
    if (!view) return "";
    const computer = view.defaults.submodules;
    const file = view.config?.submodules;
    const [mode, source]: [WorktreeSubmodules, ProjectSettingSource] = computer
      ? [computer, "computer"]
      : file
        ? [file, "file"]
        : ["recursive", "default"];
    const value = t(`projectConfig.submodules.${mode}`);
    return source === "default"
      ? t("projectConfig.inheritDefault", { value })
      : t("projectConfig.inherit", { value, source: sourceWords(source) });
  })();
  const submoduleOptions: ChipOption<SubmoduleChoice>[] = [
    { value: "inherit", label: inheritedSubmodules },
    ...MODES.map((mode) => ({ value: mode, label: t(`projectConfig.submodules.${mode}`) })),
  ];

  /** Saves one override; an empty value inherits again. */
  const save = async (patch: {
    base_branch?: string;
    submodules?: WorktreeSubmodules | "inherit";
  }) => {
    if (!view) return;
    const branch = "base_branch" in patch ? patch.base_branch : view.overrides.base_branch;
    const mode = "submodules" in patch ? patch.submodules : view.overrides.submodules;
    const overrides: ProjectConfigOverrides = {};
    if (branch) overrides.base_branch = branch;
    if (mode && mode !== "inherit") overrides.submodules = mode;
    setSaving(true);
    await saveProjectOverrides(view, overrides);
    setSaving(false);
  };

  const branchDirty = branch.trim() !== savedBranch;

  return (
    <div className="q-group">
      <div className="q-group-head">
        <h2 className="flex min-w-0 items-center gap-2">
          {view?.icon ? <img className="q-pc-icon" src={view.icon} alt="" /> : null}
          <span className="truncate">{project.name}</span>
        </h2>
      </div>
      <p className="desc q-mono" title={project.path} style={{ overflowWrap: "anywhere" }}>
        {tildePath(project.path)}
      </p>
      {!view ? (
        entry?.error ? (
          <p className="q-muted">{entry.error.message}</p>
        ) : (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={2} />
          </LoadingState>
        )
      ) : (
        <>
          <div className="q-field">
            <div className="lab">
              <div className="t">rein.json</div>
              <div className="s">
                <TrustStatus view={view} />
              </div>
            </div>
            <div className="ctl gap-2" style={{ justifyContent: "flex-end" }}>
              {/* Every approval this computer keeps, not only the current
                  file's: an older content still runs in a worktree that has
                  it, so it can go even when the file changed or is gone. */}
              {view.has_approvals ? (
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() => void revokeProjectConfig(view)}
                >
                  {t("projectConfig.withdraw")}
                </button>
              ) : null}
              {view.present ? (
                <button
                  type="button"
                  className="q-btn secondary"
                  onClick={() => openReview({ host: view.host, path: view.path })}
                >
                  {t("projectConfig.review")}
                </button>
              ) : null}
            </div>
          </div>
          {project.git ? (
            <>
              <div className="q-field">
                <div className="lab">
                  <label className="t" htmlFor={`${id}-branch`}>
                    {t("projectConfig.baseBranch.label")}
                  </label>
                  <div className="s">
                    {view.resolved.base_branch_source === "default"
                      ? t("projectConfig.usesDefault", {
                          value: t("projectConfig.baseBranch.remoteDefault"),
                        })
                      : t("projectConfig.uses", {
                          value: view.resolved.base_branch ?? "",
                          source: sourceWords(view.resolved.base_branch_source),
                        })}
                  </div>
                </div>
                <div className="ctl gap-2">
                  <input
                    id={`${id}-branch`}
                    className="q-input q-mono"
                    value={branch}
                    placeholder={inheritedBranch}
                    spellCheck={false}
                    disabled={saving}
                    onChange={(event) => setBranch(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" && branchDirty) {
                        void save({ base_branch: branch.trim() });
                      }
                    }}
                  />
                  {branchDirty ? (
                    <button
                      type="button"
                      className="q-btn primary"
                      disabled={saving}
                      onClick={() => void save({ base_branch: branch.trim() })}
                    >
                      {t("common:save")}
                    </button>
                  ) : null}
                </div>
              </div>
              <div className="q-field">
                <div className="lab">
                  <div className="t" id={`${id}-submodules`}>
                    {t("projectConfig.submodules.label")}
                  </div>
                  <div className="s">{t("projectConfig.submodules.hint")}</div>
                </div>
                <div className="ctl">
                  <ChipSelect<SubmoduleChoice>
                    block
                    label={t("projectConfig.submodules.label")}
                    value={view.overrides.submodules ?? "inherit"}
                    options={submoduleOptions}
                    disabled={saving}
                    onChange={(value) => void save({ submodules: value })}
                  />
                </div>
              </div>
            </>
          ) : null}
        </>
      )}
    </div>
  );
}

/**
 * Settings → Projects: each project's `rein.json` on the computer in front,
 * its approval, and the project's own worktree settings above the
 * computer's and the file's.
 */
export function ProjectConfigSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const online = useApp((state) => state.connection.status === "online");
  const host = useApp((state) => state.localHostId);
  const hostName = useApp((state) => (host ? (state.hosts[host]?.name ?? host) : ""));
  const projects = useProjects((state) => state.projects);
  const loaded = useProjects((state) => state.loaded);
  const defaults = useProjectConfigDefaults(host);
  const supported = getClient().projectConfig;

  const computerOptions: ChipOption<SubmoduleChoice>[] = [
    { value: "inherit", label: t("projectConfig.computerInherit") },
    ...MODES.map((mode) => ({ value: mode, label: t(`projectConfig.submodules.${mode}`) })),
  ];

  return (
    <div className="q-form">
      <h1>{t("projectConfig.title")}</h1>
      <p className="lead">{t("projectConfig.lead")}</p>

      {!online ? (
        <p className="q-muted">{t("projectConfig.offline")}</p>
      ) : !supported ? (
        <p className="q-muted">{t("projectConfig.unsupported", { computer: hostName })}</p>
      ) : (
        <>
          <div className="q-group">
            <div className="q-group-head">
              <h2>{t("projectConfig.computer", { computer: hostName })}</h2>
            </div>
            <p className="desc">{t("projectConfig.computerHint")}</p>
            <div className="q-field">
              <div className="lab">
                <div className="t">{t("projectConfig.submodules.label")}</div>
                <div className="s">{t("projectConfig.submodules.hint")}</div>
              </div>
              <div className="ctl">
                <ChipSelect<SubmoduleChoice>
                  block
                  label={t("projectConfig.submodules.label")}
                  value={defaults ? (defaults.submodules ?? "inherit") : ""}
                  options={computerOptions}
                  disabled={!defaults || !host}
                  onChange={(value) => {
                    if (host)
                      void saveProjectConfigDefaults(
                        host,
                        value === "inherit" ? {} : { submodules: value },
                      );
                  }}
                />
              </div>
            </div>
          </div>

          {!loaded ? (
            <LoadingState label={t("common:loading")}>
              <SkeletonFields rows={3} />
            </LoadingState>
          ) : projects.length === 0 ? (
            <p className="q-muted">{t("projectConfig.empty")}</p>
          ) : (
            projects.map((project) => <ProjectGroup key={project.id} project={project} />)
          )}
        </>
      )}
    </div>
  );
}
