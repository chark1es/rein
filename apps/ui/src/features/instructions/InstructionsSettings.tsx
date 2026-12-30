import { SwapLabel } from "@/components/common/SwapLabel";
import "./instructions.css";

import { type ReactNode, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, SkeletonFields } from "@/components/ui/skeleton";
import { useProjects } from "@/features/projects/store";
import {
  EachComputer,
  type SettingsComputer,
  useSettingsComputer,
} from "@/features/settingsScope/ScopedPage";
import { loadVaultSwitch, useVaultSyncOn } from "@/features/sync/store";
import type { EffectiveInstructions, HarnessKind, InstructionBlock, Project } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { harnessLabel } from "@/lib/entities";
import { formatNumber } from "@/lib/i18n";
import { cn } from "@/lib/utils";

import { LayerEditor } from "./LayerEditor";
import { instructionsSupported, readEffective } from "./store";
import { TryPrompt } from "./TryPrompt";

type Tab = "layers" | "effective";
const HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity", "acp"];

/**
 * Settings → Instructions (ADR-242): the person's instructions for all
 * projects and for one project, and what each harness receives. Each
 * computer keeps its own, so under All computers every computer has its
 * own section.
 */
export function InstructionsSettings() {
  const { t } = useTranslation("instructions");
  const [tab, setTab] = useState<Tab>("layers");
  // With vault sync on, layers are the same on every computer (DL-40): one
  // editor, the computer in front's, instead of one per computer.
  const synced = useVaultSyncOn();
  useEffect(() => {
    void loadVaultSwitch();
  }, []);
  const Computers = synced && tab === "layers" ? FrontComputer : EachComputer;
  return (
    <div className="q-form">
      <h1>{t("title")}</h1>
      <p className="lead">{t("lead")}</p>
      <SegmentedControl
        className="q-ins-tabs phone:w-full"
        aria-label={t("title")}
        value={tab}
        onValueChange={(next) => setTab(next === "effective" ? "effective" : "layers")}
      >
        <SegmentedControlItem value="layers" className="phone:min-w-0 phone:flex-1">
          {t("tabs.layers")}
        </SegmentedControlItem>
        <SegmentedControlItem value="effective" className="phone:min-w-0 phone:flex-1">
          {t("tabs.effective")}
        </SegmentedControlItem>
      </SegmentedControl>
      {synced && tab === "layers" ? <p className="q-ins-note">{t("syncedNote")}</p> : null}
      <Computers>
        {(part) =>
          !instructionsSupported(part.client) ? (
            <p className="q-ins-note">{t("unsupported", { computer: part.computer.name })}</p>
          ) : tab === "layers" ? (
            <ComputerLayers part={part} />
          ) : (
            <EffectivePrompt part={part} />
          )
        }
      </Computers>
    </div>
  );
}

/** Just the computer in front: synced layers are the same on every computer. */
function FrontComputer({ children }: { children: (part: SettingsComputer) => ReactNode }) {
  const part = useSettingsComputer();
  return part ? children(part) : null;
}

function useComputerProjects(part: SettingsComputer): Project[] | null {
  return useProjects((state) => state.byMachine[part.computer.key]?.projects ?? null);
}

/** The project picked on a computer's section, defaulting to its first. */
function useProjectPick(projects: Project[] | null): [Project | null, (id: string) => void] {
  const [picked, setPicked] = useState<string | null>(null);
  const project = projects?.find((item) => item.id === picked) ?? projects?.[0] ?? null;
  return [project, setPicked];
}

function ProjectPicker({
  projects,
  value,
  onChange,
  allowNone,
}: {
  projects: Project[];
  value: string;
  onChange: (id: string) => void;
  allowNone?: boolean;
}) {
  const { t } = useTranslation("instructions");
  return (
    <ChipSelect
      label={t("project.pick")}
      value={value}
      options={[
        ...(allowNone ? [{ value: "", label: t("effective.noProject") }] : []),
        ...projects.map((project) => ({
          value: project.id,
          label: project.name,
          hint: project.path,
        })),
      ]}
      onChange={onChange}
    />
  );
}

function ComputerLayers({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["instructions", "common"]);
  const projects = useComputerProjects(part);
  const [project, pick] = useProjectPick(projects);
  return (
    <>
      <div className="q-group">
        <h2>{t("global.title")}</h2>
        <p className="desc">{t("global.hint")}</p>
        <LayerEditor
          client={part.client}
          layer={{ kind: "global" }}
          project={false}
          label={t("global.title")}
          placeholder={t("global.placeholder")}
          editable
        />
      </div>
      <div className="q-group">
        <h2>{t("project.title")}</h2>
        <p className="desc">{t("project.hint")}</p>
        {projects === null ? (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={2} />
          </LoadingState>
        ) : projects.length === 0 || !project ? (
          <p className="q-ins-note">{t("project.empty")}</p>
        ) : (
          <>
            <div className="q-ins-picks">
              <ProjectPicker projects={projects} value={project.id} onChange={pick} />
            </div>
            <LayerEditor
              key={project.id}
              client={part.client}
              layer={{ kind: "workspace", workspace_path: project.path }}
              project
              label={t("project.title")}
              placeholder={t("project.placeholder")}
              editable
            />
          </>
        )}
      </div>
    </>
  );
}

/** What each harness receives on one computer, block by block. */
export function EffectivePrompt({ part }: { part: SettingsComputer }) {
  const { t } = useTranslation(["instructions", "common"]);
  const projects = useComputerProjects(part);
  const [harness, setHarness] = useState<HarnessKind>("claude_code");
  const [projectId, setProjectId] = useState<string>("");
  const project = projects?.find((item) => item.id === projectId) ?? null;
  const [view, setView] = useState<EffectiveInstructions | null>(null);
  const [error, setError] = useState<string | null>(null);
  const workspace = project?.path ?? null;

  useEffect(() => {
    let live = true;
    setView(null);
    setError(null);
    readEffective(part.client, { harness, workspacePath: workspace })
      .then((next) => live && setView(next))
      .catch((failure) => live && setError(errorWords(toProtoError(failure)).message));
    return () => {
      live = false;
    };
  }, [part.client, harness, workspace]);

  const name = harnessLabel(harness);
  return (
    <>
      <div className="q-group">
        <p className="desc">{t("effective.lead")}</p>
        <div className="q-ins-picks">
          <ChipSelect<HarnessKind>
            label={t("effective.harness")}
            value={harness}
            options={HARNESSES.map((kind) => ({ value: kind, label: harnessLabel(kind) }))}
            onChange={setHarness}
          />
          {projects && projects.length > 0 ? (
            <ProjectPicker
              projects={projects}
              value={projectId}
              onChange={setProjectId}
              allowNone
            />
          ) : null}
        </div>
        {error ? (
          <p className="q-ins-note err">{error}</p>
        ) : !view ? (
          <LoadingState label={t("common:loading")}>
            <SkeletonFields rows={3} />
          </LoadingState>
        ) : (
          <div className="q-list">
            <div className="q-ins-block ro">
              <div className="hd">
                <span className="t">{t("effective.base", { harness: name })}</span>
              </div>
              <div className="s">{t("effective.baseHint", { harness: name })}</div>
            </div>
            <div className="q-ins-block ro">
              <div className="hd">
                <span className="t">{t("effective.files", { harness: name })}</span>
              </div>
              <div className="s">
                {view.harness_files.length === 0 ? (
                  t("effective.filesNone")
                ) : (
                  <span className="q-mono">{view.harness_files.join("\n")}</span>
                )}
              </div>
            </div>
            {view.blocks.map((block) => (
              <BlockRow
                key={block.source}
                block={block}
                projectName={view.project?.name ?? ""}
                channel={t(`effective.channel.${view.channel}`, { harness: name })}
              />
            ))}
          </div>
        )}
      </div>
      {/* What memory adds to a first message here (WP11, ADR-240). */}
      <TryPrompt client={part.client} workspacePath={workspace} computer={part.computer.name} />
    </>
  );
}

function BlockRow({
  block,
  projectName,
  channel,
}: {
  block: InstructionBlock;
  projectName: string;
  channel: string;
}) {
  const { t } = useTranslation("instructions");
  const [open, setOpen] = useState(false);
  const included = block.state === "included";
  return (
    <div className="q-ins-block">
      <div className="hd">
        <span className="t">{t(`effective.source.${block.source}`, { project: projectName })}</span>
        <span className={cn("st", !included && "off")}>{t(`effective.state.${block.state}`)}</span>
      </div>
      {included ? (
        <>
          <div className="s">
            {channel}
            {" · "}
            {t("effective.size", {
              bytes: formatNumber(block.bytes),
              tokens: formatNumber(block.tokens),
            })}
          </div>
          <button
            type="button"
            className="q-link mt-1 text-xs"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
          >
            <SwapLabel labels={[t("effective.show"), t("effective.hide")]} on={open} />
          </button>
          {open ? <pre className="q-ins-text">{block.text}</pre> : null}
        </>
      ) : block.state === "not_sent" ? (
        <div className="s">{t("effective.notSentHint")}</div>
      ) : null}
    </div>
  );
}
