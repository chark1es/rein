import type {
  ForgeComment,
  ForgeLabel,
  ForgePrChoiceKind,
  ForgePrChoices,
  ForgePrReviewTools,
  ForgePrSubject,
  ForgePrSummary,
  ForgePrWrite,
  ForgePrWritten,
  ForgePullRequest,
  ForgeReaction,
  ForgeReview,
  ForgeReviewComment,
  ForgeReviewer,
  ForgeReviewThread,
  ForgeTextEdit,
} from "@/gen";

type Changed = {
  title?: string;
  body?: string;
  labels?: ForgeLabel[];
  reviewers: ForgeReviewer[];
  reviews: ForgeReview[];
};

/** The demo's comments and threads of one pull request, changed in place. */
type Talk = { comments: ForgeComment[]; threads: ForgeReviewThread[] };

const ME = "you";
const PEOPLE: ForgeReviewer[] = [
  { kind: "user", id: "mara-k", name: "Mara K" },
  { kind: "user", id: "tyler-o", name: "Tyler O" },
  { kind: "user", id: ME, name: "You" },
  { kind: "team", id: "platform", name: "Platform" },
];
const LABELS: ForgeLabel[] = [
  { name: "auth", color: "1d76db" },
  { name: "bug", color: "d73a4a" },
  { name: "dependencies", color: "5319e7" },
  { name: "tests", color: "0e8a16" },
];

const sameReviewer = (a: ForgeReviewer) => (b: ForgeReviewer) => a.kind === b.kind && a.id === b.id;
const keyOf = (number: number, subject: ForgePrSubject) =>
  `${number}:${subject.type === "pull_request" ? "" : subject.comment_id}`;

/** The demo's side of editing, reacting, asking for reviews and reviewing. */
export class MockPrDiscussion {
  private changed = new Map<number, Changed>();
  /** Who left which reaction. */
  private reactions = new Map<string, Map<ForgeReaction, Set<string>>>([
    ["482:c_482_1", new Map([["thumbs_up", new Set(["tyler-o"])]])],
  ]);
  private seq = 0;

  private of(number: number): Changed {
    const known = this.changed.get(number) ?? { reviewers: [], reviews: [] };
    this.changed.set(number, known);
    return known;
  }

  /** The pull request with what was done to it here. */
  apply(pr: ForgePullRequest): ForgePullRequest {
    const changed = this.of(pr.summary.number);
    const answered = new Set(changed.reviews.map((review) => review.author));
    return {
      ...pr,
      summary: { ...pr.summary, title: changed.title ?? pr.summary.title },
      body: changed.body ?? pr.body,
      labels: changed.labels ?? pr.labels,
      reviewers: [
        ...pr.reviewers.filter((review) => !answered.has(review.author)),
        ...changed.reviews,
      ],
    };
  }

  tools(summary: ForgePrSummary, talk: Talk): ForgePrReviewTools {
    const { number } = summary;
    const own = summary.author === ME;
    const open = summary.state === "open" || summary.state === "draft";
    const subject = (named: ForgePrSubject, author: string) => ({
      subject: named,
      can_edit: author === ME,
      can_react: true,
      reactions: [...(this.reactions.get(keyOf(number, named)) ?? [])]
        .filter(([, people]) => people.size > 0)
        .map(([reaction, people]) => ({
          reaction,
          count: people.size,
          mine: people.has(ME),
        })),
    });
    return {
      repo: summary.repo,
      number,
      head_sha: summary.head_sha ?? "",
      subjects: [
        subject({ type: "pull_request" }, summary.author),
        ...talk.comments.map(({ comment_id, author }) =>
          subject({ type: "comment", comment_id }, author),
        ),
        ...talk.threads
          .flatMap((thread) => thread.comments)
          .map(({ comment_id, author }) => subject({ type: "review_comment", comment_id }, author)),
      ],
      requested_reviewers: this.of(number).reviewers,
      can_request_reviewers: open,
      can_label: true,
      verdicts: !open ? [] : own ? ["comment"] : ["comment", "approve", "request_changes"],
      resolvable_threads: talk.threads
        .filter((thread) => !thread.resolved)
        .map((thread) => thread.thread_id),
      reopenable_threads: talk.threads
        .filter((thread) => thread.resolved)
        .map((thread) => thread.thread_id),
    };
  }

  choices(summary: ForgePrSummary, kind: ForgePrChoiceKind, query: string): ForgePrChoices {
    const wanted = query.toLowerCase();
    return {
      reviewers:
        kind === "reviewers"
          ? PEOPLE.filter(
              ({ id, name }) =>
                id !== summary.author && `${id} ${name ?? ""}`.toLowerCase().includes(wanted),
            )
          : [],
      labels: kind === "labels" ? LABELS : [],
      truncated: false,
      teams_hidden: false,
    };
  }

  /** Makes a change; `null` when its text or commit is not the one it names. */
  write(pr: ForgePullRequest, talk: Talk, write: ForgePrWrite, at: string): ForgePrWritten | null {
    const { number } = pr.summary;
    const changed = this.of(number);
    const done: ForgePrWritten = { changed: true, web_url: null, problem: null };
    const stale = (edit: ForgeTextEdit | null, now: string) => edit !== null && edit.before !== now;
    switch (write.type) {
      case "edit": {
        const now = this.apply(pr);
        if (stale(write.title, now.summary.title) || stale(write.body, now.body)) return null;
        if (write.title) changed.title = write.title.after;
        if (write.body) changed.body = write.body.after;
        return done;
      }
      case "edit_comment": {
        const { subject, text } = write;
        if (subject.type === "pull_request") return null;
        const comment = [
          ...talk.comments,
          ...talk.threads.flatMap((thread) => thread.comments),
        ].find((item) => item.comment_id === subject.comment_id);
        if (!comment || comment.body !== text.before) return null;
        comment.body = text.after;
        comment.updated_at = at;
        return done;
      }
      case "react": {
        const key = keyOf(number, write.subject);
        const all = this.reactions.get(key) ?? new Map<ForgeReaction, Set<string>>();
        const people = all.get(write.reaction) ?? new Set<string>();
        if (write.on) people.add(ME);
        else people.delete(ME);
        all.set(write.reaction, people);
        this.reactions.set(key, all);
        return done;
      }
      case "set_reviewers":
        changed.reviewers = [
          ...changed.reviewers.filter((one) => !write.remove.some(sameReviewer(one))),
          ...write.add,
        ];
        return done;
      case "set_labels": {
        const added = LABELS.filter((label) => write.add.includes(label.name));
        changed.labels = [
          ...(changed.labels ?? pr.labels).filter((label) => !write.remove.includes(label.name)),
          ...added,
        ];
        return done;
      }
      case "submit_review": {
        if (write.expected_head !== pr.summary.head_sha) return null;
        for (const line of write.comments) {
          this.seq += 1;
          const thread_id = `rt_review_${this.seq}`;
          const place = {
            path: line.path,
            line: line.new_line ?? line.old_line,
            side: line.new_line === null ? ("left" as const) : ("right" as const),
          };
          const comment: ForgeReviewComment = {
            ...place,
            comment_id: `rc_review_${this.seq}`,
            thread_id,
            author: ME,
            body: line.body,
            created_at: at,
            updated_at: null,
            web_url: null,
            in_reply_to: null,
          };
          talk.threads.push({
            ...place,
            thread_id,
            resolved: false,
            outdated: false,
            comments: [comment],
          });
        }
        changed.reviews = [
          {
            author: ME,
            state:
              write.verdict === "approve"
                ? "approved"
                : write.verdict === "comment"
                  ? "commented"
                  : "changes_requested",
            submitted_at: at,
            body: write.body || null,
          },
        ];
        return done;
      }
      case "resolve_thread": {
        const thread = talk.threads.find((item) => item.thread_id === write.thread_id);
        if (!thread) return null;
        thread.resolved = write.resolved;
        return done;
      }
    }
  }
}
