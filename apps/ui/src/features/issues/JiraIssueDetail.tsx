import { ExternalLinkIcon, LinkIcon, MessageSquareIcon, UnlinkIcon } from "lucide-react";
import { type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { ForgeMarkdown } from "@/components/thread/ForgeMarkdown";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { mayNotRead } from "@/features/forge/pageMemory";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
import { wasRefused } from "@/features/forge/writeOnce";
import type {
  ForgeIssueCapabilities,
  ForgeIssueUpdate,
  HostId,
  JiraCommentVisibility,
  JiraIssue,
  JiraIssueComment,
} from "@/gen";
import { usePress } from "@/hooks/use-press";
import { toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import type { FormDraft } from "@/lib/sideDrafts";
import { pushToast } from "@/lib/store/appStore";

import { joined, useCommentPages } from "./commentPages";
import {
  type IssueField,
  type IssueSave,
  type IssueText,
  UnsavedEdits,
  useIssueEdits,
} from "./issueEdits";
import type { JiraApi } from "./jira";
import type { IssuesMemory } from "./pageMemory";
import { type IssuePress, issueApis, useIssuePress } from "./press";
import { type IssueRow, issueError, relativeIssueAge } from "./store";
import { useIssueReading } from "./useIssueReading";
import { useReadAgain } from "./useTrackerReads";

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
  return { ...issue, comments: joined(issue.comments, more) };
}

/** What a change answers with, which has the first comments only, with those on screen. */
function changed(now: JiraIssue | null, answer: JiraIssue): JiraIssue {
  if (!now) return answer;
  const { comments, comments_next_cursor } = withComments(now, answer.comments);
  return { ...answer, comments, comments_next_cursor };
}

/** The account answered with an issue of another site than the row's. */
class OtherSiteError extends Error {}

/** Nothing of the issue may be shown: it was refused, or is another one. */
const isNotOurs = (cause: unknown): boolean => cause instanceof OtherSiteError || mayNotRead(cause);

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
  held = false,
  threadId,
  linked,
  fallback,
  memory,
  session = 0,
  interrupted,
  onChanged,
  onLinkChange,
  reader: given,
  api,
}: {
  /** The computer the issue is read from. */
  host: HostId;
  row: IssueRow;
  capabilities: ForgeIssueCapabilities;
  /** What the account may do was not read on this visit yet: nothing is changed. */
  held?: boolean;
  threadId: string | null;
  linked: boolean;
  /** Shown while the issue is read and nothing is known of it. */
  fallback: ReactNode;
  /** What an earlier visit read. */
  memory?: IssuesMemory;
  /** The page's read of its trackers: a new one asks again for an issue that failed. */
  session?: number;
  /** Whether the connection cut a failed read off (`useTrackerReads`). */
  interrupted?: () => boolean;
  onChanged: () => void;
  onLinkChange: () => void;
  /** The computer the page was opened on; the one in front otherwise. */
  reader?: JiraApi;
  /** A test's own reader, which also takes the changes. */
  api?: () => JiraApi;
}) {
  const { t } = useTranslation(["issues", "common"]);
  // One computer for as long as the pane is there: the cursors are its own.
  const [reader] = useState(() => given ?? api?.() ?? issueApis().jira);
  const detailKey = `${row.key}:${row.accountId}`;
  const [kept] = useState(() => memory?.details.get(detailKey));
  const [issue, setIssue] = useState<JiraIssue | null>(kept?.jira ?? null);
  const [readOnly, setReadOnly] = useState(kept?.readOnly ?? true);
  const [answers, setAnswers] = useState(false);
  /** The last read answered, so what is shown can be worked on. */
  const fresh = answers && !held;
  /** One read of this visit did: the fields are there, if only to be read. */
  const [opened, setOpened] = useState(false);
  const [loading, setLoading] = useState(true);
  const [retries, setRetries] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [visibility, setVisibility] = useState<JiraCommentVisibility | null>(null);
  const pages = useCommentPages();
  const [commentError, setCommentError] = useState<string | null>(null);
  const hintId = useId();
  const hold = usePress();
  const pressed = useIssuePress(fresh);
  const press = (): Pick<IssuePress, "jira"> | null => {
    const go = pressed();
    // A test, or a page with its own reader, gives its own.
    return go && (api ? { jira: api() } : go);
  };
  const again = useReadAgain(session, error !== null);

  const canWrite = opened && !readOnly && capabilities.write;
  const editable: IssueField[] = canWrite ? ["title", "labels", "assignees"] : [];
  if (canWrite && issue?.description_editable) editable.push("body");
  const edits = useIssueEdits({
    host,
    row,
    tracker: issue && fresh ? issueText(issue) : null,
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

  /**
   * The issue through this row's account. An id is a number that every site has
   * its own issue for: when the project was mapped to another site meanwhile, this
   * account has another issue under it.
   */
  const readHere = async (cursor: string | null) => {
    const result = await reader.read(row.accountId, row.id, cursor);
    const isHere = row.scope.tracker !== "jira" || result.issue.summary.site === row.scope.site;
    if (!isHere) throw new OtherSiteError(t("jira.otherSite"));
    return result;
  };
  const reading = useIssueReading(memory, detailKey, isNotOurs, () => {
    setIssue(null);
    setAnswers(false);
    setRetries((value) => value + 1);
  });
  const read = (cursor: string | null) => reading(readHere(cursor));
  // biome-ignore lint/correctness/useExhaustiveDependencies: the issue is read again when it is another one, or when another pane saved it
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setAnswers(false);
    const commentPage = async (from: ReturnType<typeof read>) => {
      const page = (await from).issue;
      return { comments: page.comments, next: page.comments_next_cursor };
    };
    const detail = read(null);
    Promise.all([detail, pages.reread(commentPage(detail), (cursor) => commentPage(read(cursor)))])
      .then(([result, page]) => {
        if (cancelled) return;
        setIssue({ ...result.issue, comments: page.comments, comments_next_cursor: page.next });
        setReadOnly(result.readOnly);
        setError(null);
        setLoading(false);
        setAnswers(true);
        setOpened(true);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        interrupted?.();
        if (isNotOurs(cause)) setIssue(null);
        setError(issueError(cause));
        setLoading(false);
      });
    return () => {
      cancelled = true;
      pages.stop();
    };
  }, [row.accountId, row.id, again, savedElsewhere, retries, pages, reader]);
  useEffect(() => {
    if (fresh && issue) memory?.details.set(detailKey, { jira: issue, comments: [], readOnly });
  }, [fresh, issue, readOnly, memory, detailKey]);

  // It stays until the next answer, and its button says that one is on its way.
  const failure = error ? (
    <p className="q-danger" role="alert">
      {error}{" "}
      <ActButton className="q-link" busy={loading} onClick={() => setRetries((value) => value + 1)}>
        {t("common:retry")}
      </ActButton>
    </p>
  ) : null;
  if (!issue) {
    if (!failure) return fallback;
    return (
      <div className="q-issues-detail-inner">
        <h2>{row.title}</h2>
        {failure}
      </div>
    );
  }

  const { summary } = issue;
  const known = issueText(issue);
  const canComment = opened && !readOnly && capabilities.comments;
  const needsAudience = summary.service_desk;

  const reread = () => setRetries((value) => value + 1);

  /**
   * Sends one change, unless the issue is being read again by now. When nobody
   * knows whether it was made, `lost` reads what Jira has (see `IssueDetail`).
   */
  const act = async (
    action: (go: Pick<IssuePress, "jira">) => Promise<void>,
    lost: () => void = reread,
  ) => {
    const go = press();
    if (go) {
      setBusy(true);
      try {
        await action(go);
      } catch (cause) {
        const refused = wasRefused(cause);
        pushToast({
          title: t(refused ? "detail.rejected" : "detail.unconfirmed"),
          description: issueError(cause),
          variant: "error",
        });
        if (!refused) lost();
      } finally {
        setBusy(false);
      }
      return;
    }
    pushToast({
      title: t("detail.rejected"),
      description: t("detail.notReadYet"),
      variant: "error",
    });
  };

  // A field shows what Jira saved, unless it holds an edit that was not sent.
  const update = (change: Partial<ForgeIssueUpdate>, sent: FormDraft) =>
    act(
      async (go) => {
        const updated = await go.jira
          .update(row.accountId, row.id, change)
          .catch((cause: unknown) => {
            if (toProtoError(cause).code === "conflict") edits.refused();
            throw cause;
          });
        setIssue((now) => changed(now, updated));
        edits.saved(sent);
        onChanged();
      },
      () => {
        edits.refused();
        onChanged();
      },
    );
  const save = (edit: IssueSave | null) => {
    if (edit) void update(edit.change, edit.sent);
  };

  const move = (transitionId: string) =>
    act(
      async (go) => {
        const moved = await go.jira.transition(row.accountId, row.id, transitionId);
        setIssue((now) => changed(now, moved));
        edits.saved({});
        onChanged();
      },
      () => {
        reread();
        onChanged();
      },
    );

  const loadMore = async () => {
    setBusy(true);
    try {
      await pages.more(
        () => read(issue.comments_next_cursor),
        (result) =>
          setIssue((current) =>
            current
              ? {
                  ...withComments(current, result.issue.comments),
                  comments_next_cursor: result.issue.comments_next_cursor,
                }
              : current,
          ),
        isNotOurs,
      );
    } catch (cause) {
      if (isNotOurs(cause)) {
        // As when the issue itself is refused: nothing read before stays.
        setIssue(null);
        setAnswers(false);
        setError(issueError(cause));
      } else {
        pushToast({
          title: t("detail.commentsNotLoaded"),
          description: issueError(cause),
          variant: "error",
        });
      }
    } finally {
      setBusy(false);
    }
  };

  const audienceMissing = needsAudience && visibility === null;

  const post = async () => {
    if (!comment.trim() || audienceMissing) return;
    const go = press();
    if (!go) {
      setCommentError(t("detail.notReadYet"));
      return;
    }
    setBusy(true);
    setCommentError(null);
    try {
      const posted = await go.jira.comment(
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
      if (!wasRefused(cause)) reread();
    } finally {
      setBusy(false);
    }
  };

  const toggleLink = () =>
    act(async (go) => {
      if (!threadId) return;
      if (linked) await go.jira.unlinkIssue(threadId, row.scope, row.id);
      else await go.jira.linkIssue(threadId, row.accountId, row.scope, row.id);
      onLinkChange();
    }, onLinkChange);

  const sendLabel =
    visibility === "internal" && needsAudience
      ? t("jira.sendInternal")
      : visibility === "public" && needsAudience
        ? t("jira.sendPublic")
        : t("detail.comment");

  return (
    <article
      className="q-issues-detail-inner"
      aria-label={t("detail.label")}
      aria-busy={loading || undefined}
    >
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
        <ActButton
          className="q-btn ghost"
          disabled={!threadId || busy || !fresh}
          title={threadId ? undefined : t("detail.linkNeedsThread")}
          {...hold.button(JSON.stringify([linked, threadId]), { onClick: () => void toggleLink() })}
        >
          {linked ? (
            <UnlinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          ) : (
            <LinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          )}
          <SwapLabel on={linked ? 1 : 0} labels={[t("detail.link"), t("detail.unlink")]} />
        </ActButton>
      </header>
      {failure}
      {readOnly ? <p className="q-issues-note">{t("jira.readOnly")}</p> : null}
      {canWrite ? (
        <input
          className="q-issue-title-input"
          aria-label={t("detail.titleLabel")}
          value={edits.text("title", known.title)}
          readOnly={!fresh}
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
          value={edits.text("body", known.body)}
          readOnly={!fresh}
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
                value={edits.text("labels", known.labels)}
                readOnly={!fresh}
                onChange={(event) => edits.type("labels", event.target.value)}
                onBlur={() => save(edits.leave("labels"))}
                placeholder={t("detail.labelsPlaceholder")}
              />
            </label>
            <label>
              <span>{t("create.assignee")}</span>
              <input
                value={edits.text("assignees", known.assignees)}
                readOnly={!fresh}
                onChange={(event) => edits.type("assignees", event.target.value)}
                onBlur={() => save(edits.leave("assignees"))}
                placeholder={t("create.assigneePlaceholder")}
              />
            </label>
          </div>
          <UnsavedEdits edits={edits} busy={busy || !fresh} onSave={save} />
          {issue.transitions.length > 0 ? (
            <div className="q-issues-actions">
              <ChipSelect
                label={t("jira.status")}
                value=""
                placeholder={t("jira.moveTo")}
                disabled={busy || !fresh}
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
          <ActButton
            className="q-btn ghost"
            disabled={busy || !fresh}
            onClick={() => void loadMore()}
          >
            {t("detail.loadMoreComments")}
          </ActButton>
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
            <ActButton
              className="q-btn secondary"
              busy={busy}
              disabled={!fresh || !comment.trim() || audienceMissing}
              {...hold.button(JSON.stringify([visibility, comment]), {
                onClick: () => void post(),
              })}
            >
              <SwapLabel on={busy ? 1 : 0} labels={[sendLabel, t("detail.sending")]} />
            </ActButton>
          </div>
        ) : null}
      </section>
    </article>
  );
}
