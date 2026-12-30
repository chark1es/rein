import "@/styles/draftAttachments.css";

import { GitPullRequestIcon, MessageSquareIcon, XIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { type ComposerReference, referenceKey } from "@/lib/composerReferences";
import { harnessLabel } from "@/lib/entities";
import { projectName } from "@/lib/grouping";
import { useApp } from "@/lib/store/appStore";

/** A referenced thread's card: what the agent will be told about it. */
function ThreadCard({ threadId, title }: { threadId: string; title: string }) {
  const { t } = useTranslation(["composer"]);
  const thread = useApp((state) => state.threads[threadId]);
  if (!thread) {
    return (
      <span className="q-comp-ref-card">
        <span className="t">{title}</span>
        <span className="m">{t("references.threadGone")}</span>
      </span>
    );
  }
  return (
    <span className="q-comp-ref-card">
      <span className="t">{thread.title || title}</span>
      <span className="m">
        {t("references.threadMeta", {
          project: thread.chat ? t("references.chat") : projectName(thread.workspace_path),
          harness: harnessLabel(thread.harness),
        })}
      </span>
    </span>
  );
}

/**
 * The threads and pull requests a draft refers to, above the box. Hovering
 * or focusing a chip shows what it stands for; × takes it off.
 */
export function ReferenceChips({
  references,
  onRemove,
}: {
  references: readonly ComposerReference[];
  onRemove: (key: string) => void;
}) {
  const { t } = useTranslation(["composer"]);
  const threads = useApp((state) => state.threads);
  if (references.length === 0) return null;
  return (
    <ul className="q-comp-refs" aria-label={t("references.label")}>
      {references.map((reference) => {
        const key = referenceKey(reference);
        const label =
          reference.kind === "thread"
            ? threads[reference.threadId]?.title || reference.title
            : `#${reference.number} ${reference.title}`;
        const card =
          reference.kind === "thread" ? (
            <ThreadCard threadId={reference.threadId} title={reference.title} />
          ) : (
            <span className="q-comp-ref-card">
              <span className="t">{reference.title}</span>
              <span className="m">
                {reference.repo} #{reference.number}
              </span>
            </span>
          );
        return (
          <li key={key} className="q-comp-ref" data-reference={reference.kind}>
            {reference.kind === "thread" ? (
              <MessageSquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            ) : (
              <GitPullRequestIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
            <Tip label={card} type="description" side="top">
              {/* biome-ignore lint/a11y/noNoninteractiveTabindex: the chip is focusable so its card shows from the keyboard. */}
              <span className="min-w-0 truncate" role="note" tabIndex={0} aria-label={label}>
                {label}
              </span>
            </Tip>
            <button
              type="button"
              className="q-comp-ref-x"
              aria-label={t("references.remove", { name: label })}
              onClick={() => onRemove(key)}
            >
              <XIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
            </button>
          </li>
        );
      })}
    </ul>
  );
}
