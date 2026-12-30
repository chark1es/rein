import { isImeKey } from "@/lib/softwareKeyboard";
import "./projectConfig.css";

import { ChevronRightIcon, FolderIcon } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { type ChipOption, ChipSelect } from "@/components/common/ChipSelect";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { type ScopedResource, useScopedSettings } from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import { EachComputer, type SettingsComputer } from "@/features/settingsScope/ScopedPage";
import type {
  Project,
  ProjectConfigDefaults,
  ProjectConfigOverrides,
  ProjectConfigView,
  ProjectSettingSource,
  WorktreeSubmodules,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { tildePath } from "@/lib/format";
import { getClient, sliceFor } from "@/lib/store/appStore";
import { ProjectFoldersSettings } from "../projectFolders/ProjectFoldersSettings";
import { useProjects } from "../projects/store";
import {
  configKeyParts,
  failure,
  getProjectConfigState,
  loadProjectConfig,
  openReview,
  putView,
  revokeProjectConfig,
  useProjectConfig,
  worktreeCommandsPending,
} from "./store";

/** What was edited; a field set to `undefined` inherits again. */
type OverridesPatch = {
  [K in keyof ProjectConfigOverrides]?: ProjectConfigOverrides[K] | undefined;
};

type OverrideField = keyof ProjectConfigOverrides;

/** Only `fields` of `overrides`, without the ones that inherit. */
function only(overrides: OverridesPatch, fields: OverrideField[]): ProjectConfigOverrides {
  return Object.fromEntries(
    fields.flatMap((field) => (overrides[field] ? [[field, overrides[field]]] : [])),
  );
}

/**
 * Saves the fields in `patch` and no other. A daemon that knows field edits
 * gets them with the values they had on screen, and compares under its own
 * lock (ADR-313). An older one is asked first and gets every setting merged.
 *
 * `from` is what the edit began with. When another device changed the same
 * field since, nothing is saved: it resolves to the overrides there are now,
 * to ask about.
 */
export async function saveProjectOverrides(
  view: Pick<ProjectConfigView, "host" | "path">,
  patch: OverridesPatch,
  from: OverridesPatch,
  client: ReinClient = getClient(),
): Promise<{ saved: boolean; conflict?: ProjectConfigOverrides }> {
  const { host, path } = view;
  // What is merged was read from this computer, and is written to no other.
  const { computer } = client;
  const read = () => client.request({ type: "get_project_config", host, path }, { computer });
  try {
    if (client.projectOverrideFields) {
      const fields = Object.keys(patch) as OverrideField[];
      let isKnown = true;
      try {
        const reply = await client.request(
          {
            type: "set_project_config_overrides",
            host,
            path,
            fields,
            overrides: only(patch, fields),
            expected_overrides: only(from, fields),
          },
          { computer },
        );
        putView(reply.view, client, undefined, computer);
        return { saved: true };
      } catch (error) {
        const proto = toProtoError(error);
        // An older daemon took its place before it was sent: it is asked as one, below.
        isKnown = clientSource(proto)?.kind !== "guardUnsupported";
        if (isKnown && proto.code !== "conflict") throw error;
      }
      if (isKnown) {
        const now = await read();
        putView(now.view, client, undefined, computer);
        return { saved: false, conflict: now.view.overrides };
      }
    }
    const now = await read();
    const theirs = now.view.overrides;
    const overrides = { ...theirs, ...patch } as ProjectConfigOverrides;
    for (const field of Object.keys(patch) as OverrideField[]) {
      const known = [from[field] || null, patch[field] || null];
      if (!known.includes(theirs[field] || null)) {
        putView(now.view, client, undefined, computer);
        return { saved: false, conflict: theirs };
      }
      if (!patch[field]) delete overrides[field];
    }
    const reply = await client.request(
      { type: "set_project_config_overrides", host, path, overrides },
      { computer },
    );
    putView(reply.view, client, undefined, computer);
    return { saved: true };
  } catch (error) {
    failure(error);
    return { saved: false };
  }
}

/** A computer's own daemon host, which the project config requests name. */
function hostOf(key: string): string {
  const host = sliceFor(key)?.localHostId;
  // i18n-ignore-next-line: a computer with no host yet has not said hello, a bug if reached
  if (!host) throw new Error("This computer has not said which host it is yet.");
  return host;
}

/**
 * A computer's defaults for every project (ADR-159): edited together on every
 * computer in scope. A change reads each of that computer's folders again,
 * since every resolved setting may have moved.
 */
export const projectDefaultsResource: ScopedResource<ProjectConfigDefaults> = {
  id: "project-config-defaults",
  // Sends only the changed fields: no fresh read needed first.
  partial: true,
  // Asked once its hello named its host: the requests name it.
  supported: (slice, client) => client?.projectConfig === true && slice.localHostId !== null,
  read: async (client, key) =>
    (await client.request({ type: "get_project_config_defaults", host: hostOf(key) })).defaults,
  write: async (client, next, _patch, key) => {
    const defaults: ProjectConfigDefaults = next.submodules ? { submodules: next.submodules } : {};
    const reply = await client.request({
      type: "set_project_config_defaults",
      host: hostOf(key),
      defaults,
    });
    for (const [entryKey, entry] of Object.entries(getProjectConfigState().entries)) {
      if (entry.client !== client) continue;
      const parts = configKeyParts(entryKey);
      if (parts) void loadProjectConfig(parts.host, parts.path, client);
    }
    return reply.defaults;
  },
};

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
  if (view.trust === "trusted" && worktreeCommandsPending(view))
    return <span className="q-pc-status warn">{t("projectConfig.status.worktreeCommands")}</span>;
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

function ProjectGroup({
  project,
  client,
  computer,
  projects,
}: {
  project: Project;
  /** Every project of the computer, for adding one as a folder (ADR-278). */
  projects: readonly Project[];
  client: ReinClient;
  /** The section's computer, named in the review the Review button opens. */
  computer: string;
}) {
  const { t } = useTranslation(["settings", "common"]);
  const sourceWords = useSourceWords();
  const entry = useProjectConfig(project.host, project.path, null, client);
  const view = entry?.view ?? null;
  // What is typed over the saved branch, and which one that was. Without it the
  // field shows whatever is saved, also when another device changes it.
  const [typed, setTyped] = useState<{ text: string; from: string } | null>(null);
  /** A change another device was faster with, waiting for the person's word. */
  const [clash, setClash] = useState<{
    patch: OverridesPatch;
    now: ProjectConfigOverrides;
  } | null>(null);
  const [saving, setSaving] = useState(false);
  const [open, setOpen] = useState(false);
  // Fields mount on the first open and stay, so a folded draft survives.
  const [mounted, setMounted] = useState(false);
  const bodyId = useId();
  const savedBranch = view?.overrides.base_branch ?? "";
  const branch = typed?.text ?? savedBranch;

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

  /** Saves one override, changed from what it is in `from`; an empty value inherits again. */
  const save = async (patch: OverridesPatch, from: OverridesPatch) => {
    if (!view) return;
    setSaving(true);
    const { saved, conflict } = await saveProjectOverrides(view, patch, from, client);
    setSaving(false);
    if (conflict) setClash({ patch, now: conflict });
    // The other field keeps what is being typed in it.
    if ("base_branch" in patch) {
      if (saved) setTyped(null);
      // Told about it: from here on the edit is one of the newer value.
      else if (conflict) {
        setTyped((now) => now && { ...now, from: conflict.base_branch ?? "" });
      }
    }
  };
  const saveBranch = () =>
    void save({ base_branch: branch.trim() }, { base_branch: typed?.from ?? savedBranch });

  const branchDirty = branch.trim() !== savedBranch;
  const clashOf = (overrides: OverridesPatch): string => {
    const value =
      clash && "base_branch" in clash.patch
        ? overrides.base_branch
        : overrides.submodules && t(`projectConfig.submodules.${overrides.submodules}`);
    return value || t("projectConfig.conflict.inherited");
  };

  return (
    <div className="q-pc">
      <h2>
        <button
          type="button"
          aria-expanded={open}
          aria-controls={bodyId}
          onClick={() => {
            setMounted(true);
            setOpen(!open);
          }}
        >
          {view?.icon ? (
            <img className="q-pc-icon" src={view.icon} alt="" />
          ) : (
            <FolderIcon className="q-icon q-faint" strokeWidth={1.5} aria-hidden />
          )}
          <span className="q-pc-main">
            <span className="q-pc-name">{project.name}</span>
            <span className="q-pc-dir q-mono" title={project.path}>
              {tildePath(project.path)}
            </span>
          </span>
          {view ? (
            <TrustStatus view={view} />
          ) : entry?.error ? (
            <span className="q-pc-status danger">{entry.error.message}</span>
          ) : null}
          <ChevronRightIcon className="q-icon s14 q-disclosure-chev" aria-hidden />
        </button>
      </h2>
      <div id={bodyId} className="q-pc-body" hidden={!open}>
        {!mounted ? null : !view ? (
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
                    className="q-btn ghost"
                    onClick={() => void revokeProjectConfig(view, client, entry?.computer)}
                  >
                    {t("projectConfig.withdraw")}
                  </button>
                ) : null}
                {view.present ? (
                  <button
                    type="button"
                    className="q-btn secondary"
                    onClick={() =>
                      openReview({ host: view.host, path: view.path, client, computer })
                    }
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
                      autoCapitalize="none"
                      autoCorrect="off"
                      disabled={saving}
                      onChange={(event) => {
                        const text = event.target.value;
                        setTyped(
                          text === savedBranch ? null : { text, from: typed?.from ?? savedBranch },
                        );
                      }}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" && !isImeKey(event) && branchDirty) saveBranch();
                      }}
                    />
                    {branchDirty ? (
                      <button
                        type="button"
                        className="q-btn primary"
                        disabled={saving}
                        onClick={saveBranch}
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
                      onChange={(value) =>
                        void save(
                          { submodules: value === "inherit" ? undefined : value },
                          view.overrides,
                        )
                      }
                    />
                  </div>
                </div>
              </>
            ) : null}
          </>
        )}
        {mounted ? (
          <ProjectFoldersSettings project={project} client={client} projects={projects} />
        ) : null}
      </div>
      <ConfirmDialog
        open={clash !== null}
        title={t("projectConfig.conflict.title")}
        description={
          clash
            ? t("projectConfig.conflict.body", {
                setting:
                  "base_branch" in clash.patch
                    ? t("projectConfig.baseBranch.label")
                    : t("projectConfig.submodules.label"),
                theirs: clashOf(clash.now),
                yours: clashOf(clash.patch),
              })
            : ""
        }
        confirmLabel={t("projectConfig.conflict.replace")}
        onOpenChange={(next) => {
          if (!next) setClash(null);
        }}
        onConfirm={() => {
          // Changed once more since: that is a new question.
          if (clash) void save(clash.patch, clash.now);
        }}
      />
    </div>
  );
}

/**
 * Settings → Projects (ADR-159): the submodule default every computer has,
 * edited together under All computers; then each computer's projects, each
 * with its `rein.json`, its approval and its own worktree settings.
 */
export function ProjectConfigSettings() {
  const { t } = useTranslation(["settings", "common"]);
  const scoped = useScopedSettings(projectDefaultsResource);
  const computerOptions: ChipOption<SubmoduleChoice>[] = [
    { value: "inherit", label: t("projectConfig.computerInherit") },
    ...MODES.map((mode) => ({ value: mode, label: t(`projectConfig.submodules.${mode}`) })),
  ];
  const defaults = scoped.value;
  const mixed = scoped.mixed((value) => value.submodules ?? "inherit");

  return (
    <div className="q-form">
      <h1>{t("projectConfig.title")}</h1>
      <p className="lead">{t("projectConfig.lead")}</p>

      {scoped.writable.length > 0 ? (
        <div className="q-group">
          <div className="q-group-head">
            <h2>{t("projectConfig.computerDefaults")}</h2>
          </div>
          <p className="desc">{t("projectConfig.computerHint")}</p>
          <div className="q-field">
            <div className="lab">
              <div className="t">{t("projectConfig.submodules.label")}</div>
              <div className="s">{t("projectConfig.submodules.hint")}</div>
            </div>
            <div className="ctl">
              {mixed ? <MixedLabel /> : null}
              <ChipSelect<SubmoduleChoice>
                block
                label={t("projectConfig.submodules.label")}
                value={defaults ? (defaults.submodules ?? "inherit") : ""}
                options={computerOptions}
                disabled={!defaults || scoped.saving}
                onChange={(value) => {
                  // "Inherit" clears the computer's own choice.
                  void scoped.save(
                    value === "inherit"
                      ? ({ submodules: undefined } as unknown as Partial<ProjectConfigDefaults>)
                      : { submodules: value },
                  );
                }}
              />
            </div>
          </div>
          <OutdatedNote computers={scoped.outdated} unreadable={scoped.unreadable} />
        </div>
      ) : null}

      <EachComputer>{(part) => <ComputerProjects part={part} />}</EachComputer>
    </div>
  );
}

/** One computer's projects and their `rein.json`, through its own client. */
function ComputerProjects({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["settings", "common"]);
  const key = part.computer.key;
  const projects = useProjects((state) => state.byMachine[key]?.projects ?? null);
  if (!part.client.projectConfig) {
    return (
      <p className="q-muted">{t("projectConfig.unsupported", { computer: part.computer.name })}</p>
    );
  }
  return projects === null ? (
    <LoadingState label={t("common:loading")}>
      <SkeletonFields rows={3} />
    </LoadingState>
  ) : projects.length === 0 ? (
    <p className="q-muted">{t("projectConfig.empty")}</p>
  ) : (
    <div className="q-list q-pc-list">
      {projects.map((project) => (
        <ProjectGroup
          // Nothing typed here goes along to another computer at the same address.
          key={`${part.client.computer} ${project.id}`}
          project={project}
          projects={projects}
          client={part.client}
          computer={part.computer.name}
        />
      ))}
    </div>
  );
}
