import { ExternalLinkIcon, LinkIcon, MessageSquareIcon, UnlinkIcon } from "lucide-react";
import { type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ForgeMarkdown } from "@/components/thread/ForgeMarkdown";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import type {
  ForgeIssueCapabilities,
  ForgeIssueUpdate,
  HostId,
  JiraCommentVisibility,
  JiraIssue,
  JiraIssueComment,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import type { FormDraft } from "@/lib/sideDrafts";
import { getClient, pushToast } from "@/lib/store/appStore";

import {
  type IssueField,
  type IssueSave,
  type IssueText,
  UnsavedEdits,
  useIssueEdits,
} from "./issueEdits";
import { JiraApi } from "./jira";
import { type IssueRow, issueError, relativeIssueAge } from "./store";
import { useReadAgain } from "./useTrackerReads";

const defaultApi = () => new JiraApi((request) => getClient().request(request));

/** Jira has one assignee, whose name may have a comma in it. */
const onePerson = (text: string): string[] => (text.trim() ? [text.trim()] : []);

function issueText(issue: JiraIssue): IssueText {
  return {
    title: issue.summary.title,
    body: issue.description,
    // i18n-ignore-next-line: the editable Labels field's value, split on commas when saved
    labels: issue.summary.labels.join(", "),
    assignees: issue.summary.assignees[0] ?? "",
  };
}

/** Comments already shown keep their place when a page repeats one. */
function withComments(issue: JiraIssue, more: JiraIssueComment[]): JiraIssue {
  const seen = new Set(issue.comments.map((comment) => comment.id));
  return {
    ...issue,
    comments: [...issue.comments, ...more.filter((comment) => !seen.has(comment.id))],
  };
}

/**
 * One Jira issue: its fields, its workflow's moves and its comments.
 *
 * In Jira Service Management a comment is read by the customer or only by the
 * team. The form starts with neither chosen, says who will read it, and goes
 * back to neither after each comment. It also does when the words are not the
 * ones typed here, such as a draft brought back: nobody chose who reads those.
 */
export function JiraIssueDetail({
  host,
  row,
  capabilities,
  threadId,
  linked,
  fallback,
  session = 0,
  interrupted,
  onChanged,
  onLinkChange,
  api = defaultApi,
}: {
  /** The computer the issue is read from. */
  host: HostId;
  row: IssueRow;
  capabilities: ForgeIssueCapabilities;
  threadId: string | null;
  linked: boolean;
  /** Shown while the issue is read. */
  fallback: ReactNode;
  /** The page's read of its trackers: a new one asks again for an issue that failed. */
  session?: number;
  /** Whether the connection cut a failed read off (`useTrackerReads`). */
  interrupted?: () => boolean;
  onChanged: () => void;
  onLinkChange: () => void;
  api?: () => JiraApi;
}) {
  const { t } = useTranslation(["issues", "common"]);
  const [issue, setIssue] = useState<JiraIssue | null>(null);
  const [readOnly, setReadOnly] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [visibility, setVisibility] = useState<JiraCommentVisibility | null>(null);
  const [commentError, setCommentError] = useState<string | null>(null);
  const hintId = useId();
  const again = useReadAgain(session, error !== null);

  const canWrite = !readOnly && capabilities.write;
  const editable: IssueField[] = canWrite ? ["title", "labels", "assignees"] : [];
  if (canWrite && issue?.description_editable) editable.push("body");
  const edits = useIssueEdits({
    host,
    row,
    tracker: issue ? issueText(issue) : null,
    editable,
    people: onePerson,
  });
  const { comment, savedElsewhere } = edits;
  // The words the audience was chosen for.
  const [commentHere, setCommentHere] = useState(comment);
  if (commentHere !== comment) {
    setCommentHere(comment);
    setVisibility(null);
  }

  // biome-ignore lint/correctness/useExhaustiveDependencies: `api` is a factory; the issue is read again when it is another one, or when another pane saved it
  useEffect(() => {
    let cancelled = false;
    setIssue(null);
    setError(null);
    api()
      .read(row.accountId, row.id, null)
      .then((result) => {
        if (cancelled) return;
        setIssue(result.issue);
        setReadOnly(result.readOnly);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        interrupted?.();
        setError(issueError(cause));
      });
    return () => {
      cancelled = true;
    };
  }, [row.accountId, row.id, again, savedElsewhere]);

  if (error) {
    return (
      <div className="q-issues-detail-inner">
        <h2>{row.title}</h2>
        <p className="q-danger" role="alert">
          {error}
        </p>
      </div>
    );
  }
  if (!issue) return fallback;

  const { summary } = issue;
  const canComment = !readOnly && capabilities.comments;
  const needsAudience = summary.service_desk;

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    try {
      await action();
    } catch (cause) {
      pushToast({ title: t("detail.rejected"), description: issueError(cause), variant: "error" });
    } finally {
      setBusy(false);
    }
  };

  // A field shows what Jira saved, unless it holds an edit that was not sent.
  const update = (change: Partial<ForgeIssueUpdate>, sent: FormDraft) =>
    run(async () => {
      const updated = await api()
        .update(row.accountId, row.id, change)
        .catch((cause: unknown) => {
          if (toProtoError(cause).code === "conflict") edits.refused();
          throw cause;
        });
      setIssue(updated);
      edits.saved(sent);
      onChanged();
    });
  const save = (edit: IssueSave | null) => {
    if (edit) void update(edit.change, edit.sent);
  };

  const move = (transitionId: string) =>
    run(async () => {
      setIssue(await api().transition(row.accountId, row.id, transitionId));
      edits.saved({});
      onChanged();
    });

  const loadMore = () =>
    run(async () => {
      const result = await api().read(row.accountId, row.id, issue.comments_next_cursor);
      setIssue((current) =>
        current
          ? {
              ...withComments(current, result.issue.comments),
              comments_next_cursor: result.issue.comments_next_cursor,
            }
          : current,
      );
    });

  const audienceMissing = needsAudience && visibility === null;

  const post = async () => {
    if (!comment.trim() || audienceMissing) return;
    setBusy(true);
    setCommentError(null);
    try {
      const posted = await api().comment(
        row.accountId,
        row.id,
        comment,
        needsAudience ? visibility : null,
      );
      setIssue((current) => (current ? withComments(current, [posted]) : current));
      // Text typed meanwhile is another comment, and stays.
      edits.saved({ comment });
      setVisibility(null);
    } catch (cause) {
      // The draft and its audience stay. The reason stays on the page as well:
      // it can say that the comment did arrive.
      setCommentError(issueError(cause));
    } finally {
      setBusy(false);
    }
  };

  const toggleLink = () =>
    run(async () => {
      if (!threadId) return;
      if (linked) await api().unlinkIssue(threadId, row.scope, row.id);
      else await api().linkIssue(threadId, row.accountId, row.scope, row.id);
      onLinkChange();
    });

  const sendLabel =
    visibility === "internal" && needsAudience
      ? t("jira.sendInternal")
      : visibility === "public" && needsAudience
        ? t("jira.sendPublic")
        : t("detail.comment");

  return (
    <article className="q-issues-detail-inner" aria-label={t("detail.label")}>
      <header className="q-issues-detail-head">
        <span
          className={`q-issue-state ${summary.status_category === "done" ? "q-faint" : "q-ok"}`}
        >
          {summary.status_name}
        </span>
        <span className="q-faint">{summary.key}</span>
        <span className="q-faint">{summary.issue_type}</span>
        <span style={{ flex: 1 }} />
        <a
          className="q-btn ghost"
          href={summary.url}
          target="_blank"
          rel="noopener noreferrer"
          aria-label={t("detail.openOnTracker")}
        >
          <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </a>
        <button
          type="button"
          className="q-btn ghost"
          disabled={!threadId || busy}
          title={threadId ? undefined : t("detail.linkNeedsThread")}
          onClick={() => void toggleLink()}
        >
          {linked ? (
            <UnlinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          ) : (
            <LinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          )}
          {linked ? t("detail.unlink") : t("detail.link")}
        </button>
      </header>
      {readOnly ? <p className="q-issues-note">{t("jira.readOnly")}</p> : null}
      {canWrite ? (
        <input
          className="q-issue-title-input"
          aria-label={t("detail.titleLabel")}
          value={edits.text("title")}
          onChange={(event) => edits.type("title", event.target.value)}
          onBlur={() => save(edits.leave("title"))}
        />
      ) : (
        <h2>{summary.title}</h2>
      )}
      <div className="q-issues-detail-meta">
        {summary.author ? <span>{summary.author}</span> : null}
        {summary.assignees.length > 0 ? (
          <span>{formatList(summary.assignees, "conjunction", "narrow")}</span>
        ) : null}
        {summary.labels.length > 0 ? (
          <span className="q-issue-labels">
            {summary.labels.map((label) => (
              <span key={label} className="q-issue-label">
                {label}
              </span>
            ))}
          </span>
        ) : null}
      </div>
      {canWrite && issue.description_editable ? (
        <textarea
          className="q-issue-body-input"
          aria-label={t("detail.descriptionLabel")}
          rows={8}
          value={edits.text("body")}
          onChange={(event) => edits.type("body", event.target.value)}
          onBlur={() => save(edits.leave("body"))}
        />
      ) : (
        <div className="q-issue-description">
          <ForgeMarkdown text={issue.description || t("detail.noDescription")} />
          {canWrite ? <p className="q-faint">{t("jira.descriptionLocked")}</p> : null}
        </div>
      )}
      {canWrite ? (
        <>
          <div className="q-issues-fields">
            <label>
              <span>{t("detail.labels")}</span>
              <input
                value={edits.text("labels")}
                onChange={(event) => edits.type("labels", event.target.value)}
                onBlur={() => save(edits.leave("labels"))}
                placeholder={t("detail.labelsPlaceholder")}
              />
            </label>
            <label>
              <span>{t("create.assignee")}</span>
              <input
                value={edits.text("assignees")}
                onChange={(event) => edits.type("assignees", event.target.value)}
                onBlur={() => save(edits.leave("assignees"))}
                placeholder={t("create.assigneePlaceholder")}
              />
            </label>
          </div>
          <UnsavedEdits edits={edits} busy={busy} onSave={save} />
          {issue.transitions.length > 0 ? (
            <div className="q-issues-actions">
              <ChipSelect
                label={t("jira.status")}
                value=""
                placeholder={t("jira.moveTo")}
                disabled={busy}
                options={issue.transitions.map((step) => ({
                  value: step.id,
                  label: step.status_name,
                  ...(step.name === step.status_name ? {} : { hint: step.name }),
                }))}
                onChange={(id) => void move(id)}
              />
            </div>
          ) : null}
        </>
      ) : null}
      {issue.linked_pull_requests.length > 0 ? (
        <section className="q-issues-section">
          <h3>{t("detail.linkedPrs")}</h3>
          {issue.linked_pull_requests.map((pr) => (
            <a
              key={pr.url}
              className="q-issue-pr"
              href={pr.url}
              target="_blank"
              rel="noopener noreferrer"
            >
              <span>{pr.title || pr.url}</span>
            </a>
          ))}
        </section>
      ) : null}
      <section className="q-issues-section">
        <h3>
          <MessageSquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />{" "}
          {t("detail.comments")}
        </h3>
        {issue.comments.length === 0 ? <p className="q-faint">{t("detail.noComments")}</p> : null}
        {issue.comments.map((item) => (
          <div key={item.id} className="q-issue-comment">
            <header>
              <b>{item.author || t("detail.someone")}</b>
              <span className="q-faint">{relativeIssueAge(item.created_at)}</span>
              {item.visibility ? (
                <span className="q-issue-label" data-audience={item.visibility}>
                  {t(`jira.audience.${item.visibility}`)}
                </span>
              ) : null}
            </header>
            <ForgeMarkdown text={item.body} />
          </div>
        ))}
        {issue.comments_next_cursor ? (
          <button
            type="button"
            className="q-btn ghost"
            disabled={busy}
            onClick={() => void loadMore()}
          >
            {t("detail.loadMoreComments")}
          </button>
        ) : null}
        {canComment ? (
          <div className="q-issues-comment-form">
            <textarea
              className="q-issue-notes"
              aria-label={t("detail.newComment")}
              rows={3}
              placeholder={t("detail.writeComment")}
              value={comment}
              onChange={(event) => {
                setCommentHere(event.target.value);
                edits.writeComment(event.target.value);
              }}
            />
            {commentError ? (
              <p className="q-issue-audience-hint q-danger" role="alert">
                {commentError}
              </p>
            ) : null}
            {needsAudience ? (
              <>
                <SegmentedControl
                  aria-label={t("jira.audience.label")}
                  aria-describedby={hintId}
                  value={visibility}
                  disabled={busy}
                  onValueChange={(value) => {
                    if (value) setVisibility(value as JiraCommentVisibility);
                  }}
                >
                  <SegmentedControlItem value="internal">
                    {t("jira.audience.internal")}
                  </SegmentedControlItem>
                  <SegmentedControlItem value="public">
                    {t("jira.audience.public")}
                  </SegmentedControlItem>
                </SegmentedControl>
                <p id={hintId} className="q-issue-audience-hint">
                  {t(`jira.audienceHint.${visibility ?? "none"}`)}
                </p>
              </>
            ) : null}
            <button
              type="button"
              className="q-btn secondary"
              disabled={busy || !comment.trim() || audienceMissing}
              onClick={() => void post()}
            >
              {busy ? t("detail.sending") : sendLabel}
            </button>
          </div>
        ) : null}
      </section>
    </article>
  );
}
