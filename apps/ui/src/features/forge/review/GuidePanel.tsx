import { useTranslation } from "react-i18next";

import { Checkbox } from "@/components/ui/checkbox";
import { LoadingState, SkeletonText } from "@/components/ui/skeleton";
import { readPromptModel } from "@/features/text-generation/promptModel";
import type { ForgeFileDiff, ForgeRepoRef, ThreadSummary } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { isModelPlaceholder } from "@/lib/models";
import { getClient, navigate, useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { usePrApi } from "../route/usePrRoute";
import { ActButton, SwapLabel } from "../SwapLabel";
import { shortSha } from "../store";
import { guideFreshness } from "./guide";
import {
  deleteGuide,
  type GuideSource,
  type GuideWriter,
  guideKey,
  setGuideStep,
  useGuide,
  writeGuide,
} from "./guideStore";
import type { ViewedFiles } from "./viewedFiles";
import "./review.css";

/**
 * Who writes the guide: the model chosen for rewriting prompts, else the
 * agent thread's own. With neither, nobody is asked, because a diff never
 * goes to a provider the person did not pick.
 */
type AgentOf = Pick<ThreadSummary, "harness" | "model">;

function useGuideWriter(thread: AgentOf | null): GuideWriter | null {
  const machine = useApp((state) => state.focus);
  const choice = readPromptModel(machine ?? null);
  if (choice && "generator_id" in choice) {
    return {
      harness: thread?.harness ?? "claude_code",
      model: choice.model,
      generatorId: choice.generator_id,
      label: choice.model,
    };
  }
  const picked = choice ?? thread;
  if (!picked) return null;
  const agent = HARNESS_LABELS[picked.harness];
  return {
    harness: picked.harness,
    model: picked.model,
    generatorId: null,
    label: isModelPlaceholder(picked.model) ? agent : `${agent} · ${picked.model}`,
  };
}

export function GuidePanel({
  repo,
  number,
  source,
  head,
  revision,
  files,
  viewed,
  held = false,
  thread,
  onJump,
  onReadFailed,
}: {
  repo: ForgeRepoRef;
  number: number;
  source: GuideSource;
  head: string | null;
  revision: string;
  /** The changed files loaded so far. */
  files: ForgeFileDiff[];
  viewed: ViewedFiles;
  /** The files on screen are not the pull request's as it is now: none is marked. */
  held?: boolean;
  thread: AgentOf | null;
  onJump: (path: string) => void;
  /** Why the pull request could not be read for a guide. */
  onReadFailed?: (cause: unknown) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const key = guideKey(repo, number, source);
  const { guide, work } = useGuide(key);
  const writer = useGuideWriter(thread);
  const api = usePrApi();
  const writing = work?.state === "writing";
  const start = () => {
    if (writer) void writeGuide(getClient(), repo, number, source, writer, api(), onReadFailed);
  };

  const failure =
    work?.state === "failed" ? (
      <p className="q-danger" role="alert">
        {t("guide.failed")} {work.message}
      </p>
    ) : null;
  const sends = writer ? (
    <p className="q-faint">{t("guide.sends", { writer: writer.label })}</p>
  ) : (
    <p className="q-faint">
      {t("guide.needsModel")}{" "}
      <button
        type="button"
        className="q-link"
        onClick={() =>
          navigate({ kind: "placeholder", surface: "settings", path: "/settings/chat" })
        }
      >
        {t("guide.chooseModel")}
      </button>
    </p>
  );

  if (!guide) {
    if (writing) {
      return (
        <LoadingState label={t("guide.writing")}>
          <p className="q-muted">{t("guide.writingBody")}</p>
          <SkeletonText lines={5} />
        </LoadingState>
      );
    }
    return (
      <div className="q-empty q-pr-guide-empty">
        <h3>{t("guide.none")}</h3>
        <p>{t("guide.noneBody")}</p>
        {failure}
        <button type="button" className="q-btn secondary" disabled={!writer} onClick={start}>
          {t("guide.write")}
        </button>
        {sends}
      </div>
    );
  }

  const fresh = guideFreshness(guide, head, revision, files);
  const byPath = new Map(files.map((file) => [file.path, file]));
  const row = (path: string) => {
    const file = byPath.get(path);
    return (
      <li key={path}>
        {file ? (
          <Checkbox
            checked={viewed.state(file) === "viewed"}
            disabled={held}
            aria-label={t("viewed.mark", { path })}
            onCheckedChange={(checked) => viewed.set(file, checked === true)}
          />
        ) : (
          <span className="q-pr-guide-gap" />
        )}
        <button type="button" className="q-link q-mono" onClick={() => onJump(path)}>
          {path}
        </button>
        {fresh.changed.has(path) ? (
          <span className="q-warn">{t("guide.fileChanged")}</span>
        ) : file && viewed.state(file) === "changed" ? (
          <span className="q-warn">{t("viewed.changed")}</span>
        ) : null}
      </li>
    );
  };

  return (
    <section className="q-pr-guide" aria-label={t("tabs.guide")}>
      <div className="q-pr-guide-head">
        <div role="status">
          <p className={fresh.outdated ? "q-warn" : "q-muted"}>
            {fresh.outdated
              ? guide.head
                ? t("guide.outdatedFrom", { sha: shortSha(guide.head) })
                : t("guide.outdated")
              : guide.head
                ? t("guide.currentAt", { sha: shortSha(guide.head) })
                : t("guide.current")}
            {fresh.changed.size > 0 ? (
              <> {t("guide.changedCount", { count: fresh.changed.size })}</>
            ) : null}
          </p>
        </div>
        <span className="grow" />
        <ActButton className="q-btn secondary" busy={writing} disabled={!writer} onClick={start}>
          <SwapLabel on={writing ? 1 : 0} labels={[t("guide.rewrite"), t("guide.writing")]} />
        </ActButton>
        <ActButton className="q-btn ghost" disabled={writing} onClick={() => deleteGuide(key)}>
          {t("guide.delete")}
        </ActButton>
      </div>
      {failure}
      <p className="q-pr-guide-text">{guide.summary}</p>
      <ol>
        {guide.steps.map((step, index) => (
          <li
            key={step.files[0]}
            className={cn("q-pr-guide-step", index === guide.step && "current")}
            aria-current={index === guide.step ? "step" : undefined}
          >
            <h3>
              <button
                type="button"
                onClick={() => {
                  setGuideStep(key, index);
                  if (step.files[0]) onJump(step.files[0]);
                }}
              >
                {t("guide.stepTitle", { number: index + 1, title: step.title })}
              </button>
            </h3>
            <p className="q-pr-guide-text">{step.about}</p>
            <ul>{step.files.map(row)}</ul>
          </li>
        ))}
      </ol>
      {fresh.uncovered.length > 0 ? (
        <div className="q-pr-guide-step">
          <h3>{t("guide.uncovered")}</h3>
          <ul>{fresh.uncovered.map(row)}</ul>
        </div>
      ) : null}
      <p className="q-faint">
        {t("guide.writtenBy", { writer: guide.writer, when: formatRelativeTime(guide.at) })}
        {guide.partial ? <> {t("guide.partial")}</> : null}
      </p>
      {sends}
    </section>
  );
}

/** Above the diff: which step of the guide this is, and the way to the next. */
export function GuideBar({
  repo,
  number,
  source,
  head,
  revision,
  files,
  onJump,
  onOpenGuide,
}: {
  repo: ForgeRepoRef;
  number: number;
  source: GuideSource;
  head: string | null;
  revision: string;
  files: ForgeFileDiff[];
  onJump: (path: string) => void;
  onOpenGuide: () => void;
}) {
  const { t } = useTranslation("pullRequests");
  const key = guideKey(repo, number, source);
  const { guide } = useGuide(key);
  if (!guide) return null;
  const last = guide.steps.length - 1;
  const at = Math.min(Math.max(0, guide.step), last);
  const go = (index: number) => {
    setGuideStep(key, index);
    const path = guide.steps[index]?.files[0];
    if (path) onJump(path);
  };
  return (
    <nav className="q-pr-guide-bar" aria-label={t("tabs.guide")}>
      <button type="button" className="q-link" onClick={onOpenGuide}>
        {t("guide.stepOf", {
          number: at + 1,
          total: guide.steps.length,
          title: guide.steps[at]?.title ?? "",
        })}
      </button>
      {guideFreshness(guide, head, revision, files).outdated ? (
        <span className="q-warn">{t("guide.old")}</span>
      ) : null}
      <span className="grow" />
      <ActButton className="q-btn ghost" disabled={at === 0} onClick={() => go(at - 1)}>
        {t("guide.previous")}
      </ActButton>
      <ActButton className="q-btn secondary" disabled={at === last} onClick={() => go(at + 1)}>
        {t("guide.next")}
      </ActButton>
    </nav>
  );
}
