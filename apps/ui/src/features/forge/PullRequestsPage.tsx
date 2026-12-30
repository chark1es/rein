import {
  CheckCircle2Icon,
  CircleAlertIcon,
  CircleDashedIcon,
  CircleXIcon,
  ExternalLinkIcon,
  EyeIcon,
  FolderGit2Icon,
  GitMergeIcon,
  GitPullRequestClosedIcon,
  GitPullRequestDraftIcon,
  GitPullRequestIcon,
  HandIcon,
  LoaderCircleIcon,
  MessageSquareIcon,
  MessageSquareTextIcon,
  RefreshCwIcon,
} from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { PhoneBackBar } from "@/components/shell/PhoneBack";
import { PhoneBackButton, PhoneLargeTitle, PhoneNavButton } from "@/components/shell/PhoneNav";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { Tabs, TabsCount, TabsList, TabsTab } from "@/components/ui/tabs";
import { Tip } from "@/components/ui/tooltip";
import { PrActions } from "@/features/forge/actions/PrActions";
import { hasNoActions, PANEL_ACTIONS } from "@/features/forge/actions/plan";
import { PrArtifacts } from "@/features/forge/artifacts";
import { draftPlace, useCommentDrafts } from "@/features/forge/commentDrafts";
import { DiffLines } from "@/features/forge/discussion/DiffLines";
import { useDraftReview } from "@/features/forge/discussion/draftReview";
import { ResolveThread } from "@/features/forge/discussion/ResolveThread";
import { ReviewButton } from "@/features/forge/discussion/ReviewForm";
import {
  DiscussionError,
  LabelPicker,
  ReviewerPicker,
} from "@/features/forge/discussion/SidePickers";
import { SubjectText, SubjectTitle } from "@/features/forge/discussion/SubjectText";
import { usePrDiscussion } from "@/features/forge/discussion/usePrDiscussion";
import {
  matchesRefine,
  NO_REFINE,
  type PrRefine,
  sameRefine,
} from "@/features/forge/list/listView";
import { PrListTools } from "@/features/forge/list/PrListTools";
import { CloseQuestion, PrRow } from "@/features/forge/list/PrRow";
import { useRowActions } from "@/features/forge/list/useRowActions";
import {
  actingName,
  BlockReasons,
  PrActionsPanel,
  ReviewButtons,
} from "@/features/forge/PrActions";
import {
  beginPrWrite,
  endPrWrite,
  type PrOutcome,
  usePrOutcomes,
  usePrWrites,
} from "@/features/forge/prWrites";
import { prKey, prRevision } from "@/features/forge/review/fingerprint";
import { GuideBar, GuidePanel } from "@/features/forge/review/GuidePanel";
import { diffFileId, useDiffJump } from "@/features/forge/review/useDiffJump";
import { FileViewed, ViewedProgress } from "@/features/forge/review/ViewedControls";
import { useViewedFiles } from "@/features/forge/review/viewedFiles";
import type { AccessRead } from "@/features/forge/route/account";
import { repoKey } from "@/features/forge/route/choice";
import {
  AccountPicker,
  AccountQuestion,
  RouteNote,
  RouteOffer,
  RoutePicker,
} from "@/features/forge/route/RouteControls";
import { frontApi, NotSentError, WriteUnconfirmedError } from "@/features/forge/route/request";
import {
  PrApiProvider,
  type PrRoute,
  usePrApi,
  usePrRoute,
  useRouteReturn,
} from "@/features/forge/route/usePrRoute";
import { StackMenu } from "@/features/forge/stack/StackMenu";
import {
  accountName,
  accountsForRepo,
  appendComment,
  blockReason,
  checksLabel,
  forgeLabel,
  keyedChecks,
  logCheck,
  mergeableLabel,
  mergeDiffPages,
  parsePatch,
  removeComment,
  requiredMark,
  rerunAction,
  reviewChip,
  shortSha,
  stateLabel,
  summaryChecksLabel,
} from "@/features/forge/store";
import { sameRepo } from "@/features/git-actions/logic";
import { useProjects } from "@/features/projects/store";
import type {
  ForgeAccount,
  ForgeCapabilityEntry,
  ForgeChecks,
  ForgeComment,
  ForgeCommentPage,
  ForgeCommits,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgePrAction,
  ForgePrActionKind,
  ForgePrActions,
  ForgePrFilter,
  ForgePrWrite,
  ForgePullRequest,
  ForgeRemote,
  ForgeRepoRef,
  ForgeReviewThread,
  PrLinkedThread,
  Project,
  ProtoErrorCode,
  ThreadSummary,
} from "@/gen";
import { dropEmptyFields, useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { glyphForThread } from "@/lib/agent";
import { toProtoError } from "@/lib/client/errors";
import { userSeed } from "@/lib/entities";
import { formatAge, formatList, formatNumber, formatRelativeTime } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { formDrafts } from "@/lib/sideDrafts";
import { isImeKey } from "@/lib/softwareKeyboard";
import { navigate, openNewThread, openThread, pushToast, useApp } from "@/lib/store/appStore";
import { frontThreadId, stableThreadId } from "@/lib/store/machines";
import { cn } from "@/lib/utils";

type FilterKey = "open" | "mine" | "review" | "branch";

const FILTERS: FilterKey[] = ["open", "mine", "review"];

function filterFor(key: FilterKey, branch: string | null): ForgePrFilter {
  switch (key) {
    case "mine":
      return { type: "mine" };
    case "review":
      return { type: "review_requested" };
    case "branch":
      return branch ? { type: "by_branch", branch } : { type: "open" };
    default:
      return { type: "open" };
  }
}

function repoFromQuery(): ForgeRepoRef | null {
  if (typeof window === "undefined") return null;
  const query = new URLSearchParams(window.location.search);
  const full = query.get("repo");
  if (!full) return null;
  const [owner, repo] = full.split("/");
  const forge = query.get("forge");
  const base = query.get("base");
  if (!owner || !repo || !forge || !base) return null;
  if (
    forge !== "github" &&
    forge !== "gitlab" &&
    forge !== "gitea" &&
    forge !== "forgejo" &&
    forge !== "bitbucket" &&
    forge !== "azure_devops" &&
    forge !== "bitbucket_data_center" &&
    forge !== "gitcafe" &&
    forge !== "cursor_origin" &&
    forge !== "tanstack_source"
  ) {
    return null;
  }
  return { forge, base_url: base.replace(/\/$/, ""), owner, repo };
}

/** The errors that say an action was turned down, so nothing changed. */
const REFUSALS: ReadonlySet<ProtoErrorCode> = new Set([
  "conflict",
  "forbidden",
  "invalid_request",
  "not_found",
  "rate_limited",
  "unauthorized",
  "unsupported",
]);

/** Whether an action or a write was turned down, so nothing changed. */
function wasRefused(cause: unknown): boolean {
  return cause instanceof NotSentError || REFUSALS.has(toProtoError(cause).code);
}

/** Header actions that can leave the pull request open, closed, merged or a draft. */
const CHANGES_STATE: ReadonlySet<ForgePrActionKind> = new Set([
  "merge",
  "close",
  "reopen",
  "mark_ready",
  "convert_to_draft",
]);

/** How often the page asks again while the forge works out mergeability. */
const CHECKING_RETRY_MS = 3_000;
const CHECKING_RETRIES = 8;

/**
 * The folder a thread on this repository starts in: a project that is a
 * checkout of it, else where the latest thread in it works.
 */
function startFolder(
  repo: ForgeRepoRef,
  projects: readonly Project[],
  threads: readonly ThreadSummary[],
): { host: string; workspace: string } | null {
  const host = URL.canParse(repo.base_url) ? new URL(repo.base_url).host : "";
  const name = `${host}/${repo.owner}/${repo.repo}`.toLowerCase();
  const project = projects.find((item) => item.git && item.repo?.toLowerCase() === name);
  if (project) return { host: project.host, workspace: project.path };
  const thread = threads[0];
  return thread
    ? { host: thread.host, workspace: thread.project_path ?? thread.workspace_path }
    : null;
}

/**
 * `pr` as the page may show it: at the commit whose changes are on screen. A
 * newer head is never shown as if it had been looked at; the actions name it,
 * and the page then offers to show it.
 */
function atHead(pr: ForgePullRequest, head: string | null): ForgePullRequest {
  return pr.summary.head_sha === head ? pr : { ...pr, summary: { ...pr.summary, head_sha: head } };
}

/** What a thread is picked by: its title, then its branch. */
function threadOptions(threads: ThreadSummary[]) {
  return threads.map((thread) => ({
    value: thread.thread_id,
    label: thread.title,
    ...(thread.branch ? { hint: thread.branch } : {}),
  }));
}

function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

/** A check's run time in the narrow column: "42s", "3m 5s", "3min 5s". */
function duration(ms: bigint | null): string {
  if (ms === null) return "";
  const unit = (value: number, name: "minute" | "second") =>
    formatNumber(value, { style: "unit", unit: name, unitDisplay: "narrow" });
  const total = Math.round(Number(ms) / 1000);
  if (total < 60) return unit(total, "second");
  return formatList(
    [unit(Math.floor(total / 60), "minute"), unit(total % 60, "second")],
    "unit",
    "narrow",
  );
}

/** "now" under a minute, otherwise the one-unit age ("5m"). */
function isNow(iso: string): boolean {
  const then = Date.parse(iso);
  return Number.isFinite(then) && Date.now() - then < 60_000;
}

function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** One tab's own load failure, with the rest of the PR still on screen. */
function TabError({
  title,
  message,
  onRetry,
}: {
  title: string;
  message: string;
  onRetry: () => void;
}) {
  const { t } = useTranslation("common");
  return (
    <div className="q-empty" style={{ margin: "18px 0" }}>
      <h3>{title}</h3>
      <p>{message}</p>
      <button type="button" className="q-btn secondary" onClick={onRetry}>
        {t("retry")}
      </button>
    </div>
  );
}

const PR_SKEL_WIDTHS = ["58%", "44%", "66%", "52%", "38%", "61%"];

/**
 * One tab's request still in flight: placeholders shaped like that tab's
 * rows (comments, commits, checks or changed files), so nothing jumps when
 * the data arrives.
 */
function TabLoading({ label, kind }: { label: string; kind: TabSkeletonKind }) {
  return (
    <LoadingState label={label}>
      <TabSkeleton kind={kind} />
    </LoadingState>
  );
}

type TabSkeletonKind = "comments" | "commits" | "checks" | "files";

/** The placeholder rows for one tab, without their own loading region. */
function TabSkeleton({ kind }: { kind: TabSkeletonKind }) {
  return (
    <>
      {kind === "comments"
        ? PR_SKEL_WIDTHS.slice(0, 2).map((width) => (
            <div className="q-cmt" key={width}>
              <div className="q-cmt-h">
                <Skeleton shape="circle" width={18} height={18} />
                <Skeleton width={80} height={10} />
                <Skeleton width={36} height={8} />
              </div>
              <SkeletonText lines={2} />
            </div>
          ))
        : null}
      {kind === "commits"
        ? PR_SKEL_WIDTHS.slice(0, 4).map((width) => (
            <div className="q-commit" key={width}>
              <div className="grow q-skel-text" style={{ gap: 6 }}>
                <Skeleton width={width} height={10} />
                <Skeleton width={96} height={8} />
              </div>
              <Skeleton width={56} height={9} />
            </div>
          ))
        : null}
      {kind === "checks" ? (
        <>
          <Skeleton width={160} height={10} className="mb-2.5" />
          {PR_SKEL_WIDTHS.slice(0, 4).map((width) => (
            <div className="q-chk" key={width}>
              <Skeleton shape="circle" width={14} height={14} />
              <span className="grow">
                <Skeleton width={width} height={10} />
              </span>
            </div>
          ))}
        </>
      ) : null}
      {kind === "files"
        ? PR_SKEL_WIDTHS.slice(0, 2).map((width) => (
            <div className="q-dfile" key={width}>
              <div className="q-dfile-h">
                <Skeleton width={width} height={10} />
                <span className="grow" />
                <Skeleton width={44} height={9} />
              </div>
              <Skeleton shape="block" height={120} style={{ borderRadius: 0 }} />
            </div>
          ))
        : null}
    </>
  );
}

/** One `.q-row` pull request: state glyph, title, then repo and age. */
function PrRowsSkeleton({ rows }: { rows: number }) {
  return (
    <>
      {PR_SKEL_WIDTHS.slice(0, rows).map((width) => (
        <div key={width} className="q-row">
          <span className="q-row-st">
            <Skeleton shape="circle" width={14} height={14} />
          </span>
          <span className="q-row-main">
            <span className="q-row-l1" style={{ height: 18 }}>
              <Skeleton width={width} height={10} />
            </span>
            <span className="q-row-l2" style={{ height: 16 }}>
              <Skeleton width={120} height={8} />
            </span>
          </span>
        </div>
      ))}
    </>
  );
}

/**
 * "View log" and "Re-run failed" under a checks list. View log is a link to
 * the forge's own log page. Re-run is the forge's API where it has one; where
 * it does not, the button stays but is disabled and its tooltip says why.
 */
function ChecksActions({
  checks,
  busy,
  onRerun,
  showLog = true,
}: {
  checks: ForgeChecks;
  busy: boolean;
  onRerun: () => void;
  /** The Checks tab already has a View log on every row. */
  showLog?: boolean;
}) {
  const { t } = useTranslation("pullRequests");
  const log = showLog ? logCheck(checks) : null;
  const rerun = rerunAction(checks);
  const blocked = rerun.kind !== "ready";
  return (
    <div className="flex gap-1.5 mt-2">
      {log?.details_url ? (
        <a
          className="q-btn secondary"
          href={log.details_url}
          target="_blank"
          rel="noopener noreferrer"
        >
          {t("checks.viewLog")}
        </a>
      ) : null}
      <span title={blocked ? rerun.reason : undefined}>
        <button type="button" className="q-btn ghost" disabled={blocked || busy} onClick={onRerun}>
          {busy ? t("checks.rerunning") : t("checks.rerunFailed")}
        </button>
      </span>
    </div>
  );
}

/** The list row's leading glyph: the PR's state at a glance, like the forge. */
function PrStateIcon({ state }: { state: ForgePullRequest["summary"]["state"] }) {
  const Icon =
    state === "draft"
      ? GitPullRequestDraftIcon
      : state === "merged"
        ? GitMergeIcon
        : state === "closed"
          ? GitPullRequestClosedIcon
          : GitPullRequestIcon;
  return <Icon className="q-icon s14" strokeWidth={1.75} aria-hidden />;
}

function CheckIcon({ status }: { status: string }) {
  if (status === "success")
    return <CheckCircle2Icon className="q-icon s14 q-ok" strokeWidth={1.5} aria-hidden />;
  if (
    status === "failure" ||
    status === "timed_out" ||
    status === "cancelled" ||
    status === "action_required"
  ) {
    return <CircleXIcon className="q-icon s14 q-danger" strokeWidth={1.5} aria-hidden />;
  }
  if (status === "in_progress")
    return <LoaderCircleIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />;
  return <CircleDashedIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />;
}

function PrSkeleton() {
  const { t } = useTranslation("pullRequests");
  return (
    <LoadingState className="q-page" label={t("loading")}>
      <div style={{ maxWidth: 860, margin: "0 auto", padding: "24px 32px" }}>
        <Skeleton width={220} height={18} className="mb-4" />
        <div className="q-rows">
          <PrRowsSkeleton rows={4} />
        </div>
      </div>
    </LoadingState>
  );
}

function EmptyForge({ onSettings }: { onSettings: () => void }) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-page">
      <div className="q-center-empty">
        <div className="q-empty w-100">
          <GitPullRequestIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
          <h3>{t("noForge.title")}</h3>
          <p>{t("noForge.body")}</p>
          <button type="button" className="q-btn primary" onClick={onSettings}>
            {t("noForge.action")}
          </button>
        </div>
      </div>
    </div>
  );
}

function NoRepo({ onSettings }: { onSettings: () => void }) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-page">
      <div className="q-center-empty">
        <div className="q-empty w-105">
          <GitPullRequestIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
          <h3>{t("noRepo.title")}</h3>
          <p>{t("noRepo.body")}</p>
          <button type="button" className="q-btn secondary" onClick={onSettings}>
            {t("noRepo.action")}
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * Accounts, repositories and pull requests are read through the computer in
 * front, so another one starts afresh.
 */
export function PullRequestsPage() {
  const front = useApp((state) => state.focus);
  return <PullRequests key={front ?? ""} />;
}

function PullRequests() {
  const { t } = useTranslation(["pullRequests", "common"]);
  const isPhone = useIsPhone();
  const threads = useApp((state) => state.threads);
  const openThreadId = useApp((state) => frontThreadId(state.ui.selectedThreadId));
  // A cold deep link mounts this page before the socket handshake finishes.
  const connection = useApp((state) => state.connection.status);
  const [accounts, setAccounts] = useState<ForgeAccount[]>([]);
  const [capabilities, setCapabilities] = useState<ForgeCapabilityEntry[]>([]);
  // Whether the account list ever arrived. Until then no request may leave the
  // choice of account to the daemon: another one could match by the time it
  // answers.
  const [accountsRead, setAccountsRead] = useState(false);
  const [loadingAccounts, setLoadingAccounts] = useState(true);
  const [accountsError, setAccountsError] = useState<string | null>(null);
  const [repos, setRepos] = useState<ForgeRemote[]>([]);
  const [repo, setRepo] = useState<ForgeRepoRef | null>(() => repoFromQuery());
  // Which repositories each thread workspace has a remote for.
  const [workspaceRepos, setWorkspaceRepos] = useState<ReadonlyMap<string, ForgeRemote[]>>(
    () => new Map(),
  );
  /** The remotes last read, for a workspace that cannot be read now. */
  const knownRepos = useLatest(workspaceRepos);
  /** The repository on screen, for an answer about the one before. */
  const shownRepo = useLatest(repo);
  const [defaultBranch, setDefaultBranch] = useState<string | null>(null);
  const [detecting, setDetecting] = useState(true);
  const [filter, setFilter] = useState<FilterKey>("open");
  const [page, setPage] = useState(1);
  const [prs, setPrs] = useState<ForgePullRequest["summary"][]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [refine, setRefine] = useState<PrRefine>(NO_REFINE);

  const threadList = useMemo(() => Object.values(threads), [threads]);
  // Paths as one string: a thread that only did some work changes nothing here.
  const workspaceKey = useMemo(
    () =>
      JSON.stringify([
        ...new Set(threadList.map((thread) => thread.workspace_path).filter(Boolean)),
      ]),
    [threadList],
  );
  // Only a thread that works in this repository may push to it or get its
  // pull requests. The open thread comes first, then the latest active.
  const repoThreads = useMemo(() => {
    if (!repo) return [];
    const rank = (thread: ThreadSummary) => (thread.thread_id === openThreadId ? 0 : 1);
    return threadList
      .filter(
        (thread) =>
          !thread.parent_thread_id &&
          workspaceRepos.get(thread.workspace_path)?.some((remote) => sameRepo(remote.repo, repo)),
      )
      .sort((a, b) => rank(a) - rank(b) || b.last_activity.localeCompare(a.last_activity));
  }, [threadList, workspaceRepos, repo, openThreadId]);
  const branchThreads = useMemo(
    () => repoThreads.filter((thread) => thread.branch && thread.branch !== defaultBranch),
    [repoThreads, defaultBranch],
  );
  const threadBranch = branchThreads[0]?.branch ?? null;
  const listBranch = filter === "branch" ? threadBranch : null;
  const filters = useMemo(
    () => (threadBranch ? [...FILTERS, "branch" as const] : FILTERS),
    [threadBranch],
  );

  const frontAccess = useMemo<AccessRead>(
    () => (accountsRead ? { accounts, capabilities } : accountsError ? "failed" : undefined),
    [accountsRead, accountsError, accounts, capabilities],
  );
  const route = usePrRoute(repo, frontAccess, reloadNonce);
  const { status: accountStatus, id: accountId } = route.account;
  const canRead = accounts.length > 0 || route.elsewhere;

  const openSettings = () =>
    navigate({ kind: "placeholder", surface: "settings", path: "/settings/forges" });

  useEffect(() => {
    void reloadNonce;
    // The first paint can beat the handshake; wait for it instead of showing
    // "daemon is not connected" as a forge failure.
    if (connection === "connecting") return;
    let cancelled = false;
    setLoadingAccounts(true);
    setAccountsError(null);
    frontApi()
      .accounts()
      .then((result) => {
        if (cancelled) return;
        setAccounts(result.accounts);
        setCapabilities(result.capabilities);
        setAccountsRead(true);
        setLoadingAccounts(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setAccountsError(cause instanceof Error ? cause.message : String(cause));
        setLoadingAccounts(false);
      });
    return () => {
      cancelled = true;
    };
  }, [reloadNonce, connection]);

  // Read each workspace's remotes. They say which threads work in the chosen
  // repository, and choose the first one unless the URL names it.
  useEffect(() => {
    void accounts;
    const fromQuery = repoFromQuery();
    if (fromQuery) {
      // The same repository stays the same object, so nothing loads again.
      setRepo((current) => (current && sameRepo(current, fromQuery) ? current : fromQuery));
    }
    if (!canRead) {
      setDetecting(false);
      return;
    }
    let cancelled = false;
    setDetecting(!fromQuery);
    void (async () => {
      const found = new Map<string, ForgeRemote[]>();
      for (const workspace of JSON.parse(workspaceKey) as string[]) {
        if (cancelled) return;
        try {
          found.set(workspace, await frontApi().detectRepo(workspace));
        } catch {
          // A workspace without a forge remote is not an error, and one that
          // cannot be read during a dropped connection keeps its remotes.
          const known = knownRepos.current.get(workspace);
          if (known) found.set(workspace, known);
        }
      }
      if (cancelled) return;
      setWorkspaceRepos(found);
      if (fromQuery) return;
      // Two workspaces in the same checkout report the same remote; React and
      // the repository picker want one entry per remote and repository.
      const unique = [
        ...new Map(
          [...found.values()]
            .flat()
            .map((item) => [
              `${item.remote}:${item.repo.forge}:${item.repo.base_url}:${item.repo.owner}/${item.repo.repo}`,
              item,
            ]),
        ).values(),
      ];
      setRepos(unique);
      setRepo((current) => current ?? unique[0]?.repo ?? null);
      setDetecting(false);
    })();
    return () => {
      cancelled = true;
    };
  }, [accounts, canRead, workspaceKey]);

  // The branch pull requests open into, and the one no request starts from.
  const hasAccount = accountStatus === "ready" && route.account.account !== undefined;
  useEffect(() => {
    setDefaultBranch(null);
    if (!repo || !hasAccount) return;
    let cancelled = false;
    route
      .api()
      .repoInfo(repo, accountId)
      .then((info) => {
        if (!cancelled) setDefaultBranch(info.default_branch);
      })
      .catch(() => {
        // The person names the base branch themselves.
      });
    return () => {
      cancelled = true;
    };
  }, [repo, route.api, accountId, hasAccount]);

  // Rows are acted on through the route of the repository they came from.
  const clearRows = () => {
    setPrs([]);
    setHasMore(false);
    setPage(1);
  };
  // Rows, and the page reached in them, belong to one repository as one
  // account on one computer sees it. Whatever changes that, a pick or an
  // account that went away, the old rows leave before anything else is read.
  const source = [
    route.machine ?? "",
    repo ? repoKey(repo) : "",
    accountStatus,
    accountId ?? "",
  ].join(" ");
  const [listed, setListed] = useState<string | null>(null);
  if (listed !== source) {
    setListed(source);
    clearRows();
    setListError(null);
    setListLoading(repo !== null);
  }

  // The list reloads when the repo, account, filter or page changes.
  useEffect(() => {
    void reloadNonce;
    if (!repo) {
      setPrs([]);
      setListLoading(false);
      return;
    }
    if (accountStatus !== "ready") {
      setListLoading(accountStatus === "reading");
      return;
    }
    let cancelled = false;
    setListLoading(true);
    setListError(null);
    route
      .api()
      .listPrs(repo, filterFor(filter, listBranch), page, accountId)
      .then((result) => {
        if (cancelled) return;
        setPrs((current) => (page === 1 ? result.prs : [...current, ...result.prs]));
        setHasMore(result.hasMore);
        setListLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setListError(cause instanceof Error ? cause.message : String(cause));
        setListLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [repo, route.api, accountStatus, accountId, filter, page, reloadNonce, listBranch]);

  // A refresh reads the list again from page one. Re-reading the current page
  // after "Load more" would append that page a second time.
  const reloadList = () => {
    setPage(1);
    setReloadNonce((value) => value + 1);
  };
  useRouteReturn(route.online, () => {
    if (listError) reloadList();
  });
  const closeDetail = () => {
    setSelected(null);
    reloadList();
  };
  // Shown in place of the list, unless there is no account to read it with.
  const onDetail =
    selected !== null &&
    repo !== null &&
    (accountStatus === "reading" || accountStatus === "ready");
  useBackLayer(onDetail, closeDetail);

  const visiblePrs = useMemo(() => prs.filter((pr) => matchesRefine(pr, refine)), [prs, refine]);
  const canAct = route.access.capabilities.some(
    (entry) => entry.forge === repo?.forge && entry.capabilities.pull_request_actions,
  );
  const rowActions = useRowActions({
    rows: visiblePrs,
    accountId: canAct ? accountId : null,
    openApi: route.api,
    onChanged: (changed, state) =>
      setPrs((current) =>
        current.map((pr) =>
          prKey(pr.repo, pr.number) === prKey(changed.repo, changed.number)
            ? { ...pr, state, draft: state === "draft" }
            : pr,
        ),
      ),
  });

  // Read again after a dropped connection, the accounts already here stay, and
  // with them the page and what is being written on it.
  if (loadingAccounts && !accountsRead) return <PrSkeleton />;
  if (accountsError && accounts.length === 0 && !route.away) {
    return (
      <main className="q-main" aria-label={t("title")}>
        <div className="q-page">
          <div className="q-center-empty">
            <div className="q-empty w-105">
              <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
              <h3>{t("accountsFailed")}</h3>
              <p>{accountsError}</p>
              <button
                type="button"
                className="q-btn secondary"
                onClick={() => setReloadNonce((value) => value + 1)}
              >
                {t("common:retry")}
              </button>
            </div>
          </div>
        </div>
      </main>
    );
  }
  if (!canRead && route.reading) return <PrSkeleton />;
  if (!canRead) return <EmptyForge onSettings={openSettings} />;

  if (selected !== null && repo && accountStatus === "reading") {
    return (
      <>
        <PhoneBackBar label={t("title")} ariaLabel={t("detail.back")} onBack={closeDetail} />
        <PrSkeleton />
      </>
    );
  }
  // Without an account to use, the list below asks for one first. Another
  // account starts the detail afresh (its key), so nothing it did not read or
  // write itself stays on the page.
  if (selected !== null && repo && accountStatus === "ready") {
    return (
      <PrApiProvider value={route.api}>
        <PrDetail
          key={`${route.machine ?? ""}:${accountId ?? ""}:${repoKey(repo)}#${selected}`}
          repo={repo}
          number={selected}
          route={route}
          threads={threadList}
          repoThreads={repoThreads}
          defaultBranch={defaultBranch}
          onBack={closeDetail}
          onOpenSettings={openSettings}
          onOpenPr={setSelected}
        />
      </PrApiProvider>
    );
  }

  if (!repo) {
    if (detecting) return <PrSkeleton />;
    return (
      <main className="q-main" aria-label={t("title")}>
        <header className="q-page-head">
          <h1>{t("title")}</h1>
        </header>
        <NoRepo onSettings={openSettings} />
      </main>
    );
  }

  return (
    <main className="q-main" aria-label={t("title")}>
      {isPhone ? (
        <PhoneLargeTitle
          title={t("title")}
          actions={
            <PhoneNavButton label={t("refresh")} onClick={reloadList}>
              <RefreshCwIcon
                className={cn("q-icon s22", listLoading && "q-spin")}
                strokeWidth={1.5}
                aria-hidden
              />
            </PhoneNavButton>
          }
        />
      ) : null}
      <header className="q-page-head q-pr-list-head">
        {isPhone ? null : <h1>{t("title")}</h1>}
        <span className="q-faint text-xs">
          {repo.owner}/{repo.repo}
        </span>
        {repos.length > 1 ? (
          <ChipSelect
            label={t("repository")}
            value={repoKey(repo)}
            options={repos.map((item) => ({
              value: repoKey(item.repo),
              label: `${item.repo.owner}/${item.repo.repo}`,
              hint: item.remote,
            }))}
            onChange={(value) => {
              const next = repos.find((item) => repoKey(item.repo) === value);
              if (next) {
                // The same repository reads nothing again, so its rows stay.
                if (next.repo !== repo) clearRows();
                setRepo(next.repo);
                setPage(1);
                // The next repository's threads are on other branches.
                setFilter((current) => (current === "branch" ? "open" : current));
              }
            }}
          />
        ) : null}
        <RoutePicker route={route} repo={repo} onChosen={clearRows} />
        <AccountPicker route={route} repo={repo} />
        <span className="grow" />
        <SegmentedControl
          className="max-[760px]:order-last max-[760px]:basis-full max-[760px]:overflow-x-auto max-[760px]:[scrollbar-width:none] max-[760px]:[&>[data-slot=segmented-control-item]]:flex-1"
          aria-label={t("filters.label")}
          value={filter}
          onValueChange={(value) => {
            if (!value) return;
            setFilter(value as typeof filter);
            setPage(1);
          }}
        >
          {filters.map((key) => (
            <SegmentedControlItem key={key} value={key}>
              {t(`filters.${key}`)}
            </SegmentedControlItem>
          ))}
        </SegmentedControl>
        <OpenPrButton
          key={repoKey(repo)}
          repo={repo}
          threads={branchThreads}
          defaultBranch={defaultBranch}
          accounts={accountsForRepo(accounts, repo)}
          onOpened={(pr, shown) => {
            // The list may be another repository's by now, and the person may
            // be reading something else.
            if (!shownRepo.current || !sameRepo(shownRepo.current, repo)) return;
            setPrs((current) => [pr.summary, ...current]);
            if (shown) setSelected(pr.summary.number);
          }}
        />
        {isPhone ? null : (
          <Tip label={t("refresh")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("refresh")}
              aria-busy={listLoading || undefined}
              onClick={reloadList}
            >
              <RefreshCwIcon
                className={cn("q-icon", listLoading && "q-spin")}
                strokeWidth={1.5}
                aria-hidden
              />
            </button>
          </Tip>
        )}
      </header>
      <div className="q-scroll">
        <PrListTools
          list={filter}
          lists={filters}
          refine={refine}
          onRefine={setRefine}
          onApply={(view) => {
            const { name: _name, list, ...next } = view;
            setRefine(next);
            setFilter(list);
            setPage(1);
          }}
        />
        {accountStatus === "choose" ? (
          <AccountQuestion route={route} repo={repo} />
        ) : listError && route.offers.length > 0 ? (
          <RouteOffer route={route} repo={repo} onChosen={clearRows} />
        ) : listError ? (
          <div className="q-center-empty">
            <div className="q-empty w-105">
              <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
              <h3>{t("listFailed")}</h3>
              <p>{listError}</p>
              <button
                type="button"
                className="q-btn secondary"
                onClick={() => setReloadNonce((value) => value + 1)}
              >
                {t("common:retry")}
              </button>
            </div>
          </div>
        ) : listLoading && prs.length === 0 ? (
          <LoadingState className="q-rows" label={t("loading")}>
            <PrRowsSkeleton rows={5} />
          </LoadingState>
        ) : prs.length === 0 ? (
          <div className="q-center-empty">
            <div className="q-empty w-95">
              <GitPullRequestIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
              <h3>
                {filter === "review"
                  ? t("empty.review")
                  : filter === "branch"
                    ? t("empty.branch")
                    : t("empty.open")}
              </h3>
              <p>
                {filter === "mine"
                  ? t("empty.mineBody")
                  : filter === "review"
                    ? t("empty.reviewBody")
                    : filter === "branch"
                      ? threadBranch
                        ? t("empty.branchBody", { branch: threadBranch })
                        : t("empty.thisBranchBody")
                      : t("empty.openBody")}
              </p>
            </div>
          </div>
        ) : (
          <div className="q-rows q-pr-rows">
            {visiblePrs.length === 0 ? (
              <p className="q-muted px-2.5 py-3" role="status">
                {t("refine.noMatch")}
              </p>
            ) : null}
            {visiblePrs.map((pr, index) => {
              const state = stateLabel(pr.state);
              const checks = summaryChecksLabel(pr.checks);
              const review = reviewChip(pr.review);
              return (
                <PrRow
                  key={`${pr.repo.owner}/${pr.repo.repo}#${pr.number}`}
                  pr={pr}
                  index={index}
                  actions={rowActions}
                >
                  <button type="button" className="q-row" onClick={() => setSelected(pr.number)}>
                    <span className={`q-row-st q-pr-st ${pr.state}`}>
                      <PrStateIcon state={pr.state} />
                    </span>
                    <span className="q-row-main">
                      <span className="q-row-l1">
                        <span className="q-row-title" title={pr.title}>
                          {pr.title}
                        </span>
                        <span className="q-pr-num q-num">#{pr.number}</span>
                      </span>
                      <span className="q-row-l2">
                        <span className={`q-pr-state ${state.tone}`}>{state.label}</span>
                        <span
                          className="q-pr-branch"
                          title={`${pr.head_branch} → ${pr.base_branch}`}
                        >
                          <span className="q-pr-head-ref">{pr.head_branch}</span>
                          <span className="q-pr-arrow" aria-hidden>
                            →
                          </span>
                          <span className="q-pr-base-ref">{pr.base_branch}</span>
                        </span>
                        {checks || review ? (
                          <span className="q-pr-signals">
                            {checks ? (
                              <span className={`q-pr-checks ${pr.checks}`}>{checks}</span>
                            ) : null}
                            {review ? (
                              <span className={`q-pr-review ${review.tone}`}>{review.label}</span>
                            ) : null}
                          </span>
                        ) : null}
                      </span>
                    </span>
                  </button>
                </PrRow>
              );
            })}
            {/* Only a later page adds rows below the list; a refresh or a filter
                change reloads page one in place, so it adds no placeholder rows. */}
            {listLoading && page > 1 ? (
              <LoadingState label={t("common:loading")}>
                <PrRowsSkeleton rows={2} />
              </LoadingState>
            ) : hasMore ? (
              <div className="py-3 px-2">
                {sameRefine(refine, NO_REFINE) ? null : (
                  <p className="q-faint mb-2 text-xs">{t("refine.loadedOnly")}</p>
                )}
                <button
                  type="button"
                  className="q-btn secondary"
                  disabled={listLoading}
                  onClick={() => setPage((value) => value + 1)}
                >
                  {t("loadMore")}
                </button>
              </div>
            ) : null}
          </div>
        )}
      </div>
      <CloseQuestion actions={rowActions} />
    </main>
  );
}

/** What a pull request is opened from: a thread, the branch it was on then, and its title. */
type PrHead = { host: string; threadId: string; branch: string; title: string };

/** `thread` as it is now, or null without a branch. */
function headOf(thread: ThreadSummary): PrHead | null {
  const { host, thread_id: threadId, branch, title } = thread;
  return branch ? { host, threadId, branch, title } : null;
}

/** Where the text of a pull request to `repo` is kept until it is open. */
function openPrDraft(repo: ForgeRepoRef, head: PrHead | null): string[] {
  const name = `${repo.forge}:${repo.base_url}:${repo.owner}/${repo.repo}`;
  return ["open-pr", name, head?.host ?? "", head?.threadId ?? ""];
}

/** The page keys it by repository: another one never shows its dialog or its text. */
function OpenPrButton({
  repo,
  threads,
  defaultBranch,
  accounts,
  onOpened,
}: {
  repo: ForgeRepoRef;
  /** Threads whose branch can become a pull request on `repo`. */
  threads: ThreadSummary[];
  defaultBranch: string | null;
  /** The accounts for `repo` on the computer in front, which opens it. */
  accounts: ForgeAccount[];
  /** `shown`: the dialog it was opened from is still there. */
  onOpened: (pr: ForgePullRequest, shown: boolean) => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [open, setOpen] = useState(false);
  /**
   * What the dialog opens from. It stays with this thread and branch: it never
   * stands for another one because the thread changed branch or went.
   */
  const [head, setHead] = useState<PrHead | null>(null);
  const [busy, setBusy] = useState(false);
  /** The dialog on screen, for an answer that outlives it. */
  const shown = useRef<object | null>(null);
  useEffect(
    () => () => {
      shown.current = null;
    },
    [],
  );
  const ready =
    head !== null &&
    threads.some((item) => item.thread_id === head.threadId && item.branch === head.branch);
  const written = useFormDraft(openPrDraft(repo, head));
  const title = written.typed.title ?? head?.title ?? "";
  const body = written.typed.body ?? "";
  const base = written.typed.base ?? defaultBranch ?? "main";

  const close = () => {
    shown.current = null;
    setOpen(false);
  };

  const start = () => {
    const next = threads[0] ? headOf(threads[0]) : null;
    if (!next) return;
    dropEmptyFields(openPrDraft(repo, next), ["title", "base"]);
    shown.current = {};
    setHead(next);
    setOpen(true);
  };

  const choose = (threadId: string) => {
    const thread = threads.find((item) => item.thread_id === threadId);
    const next = thread ? headOf(thread) : null;
    if (!next) return;
    // The text goes along to a thread that has none of its own.
    const text = written.read();
    const to = openPrDraft(repo, next);
    if (
      threadId !== head?.threadId &&
      Object.keys(text).length > 0 &&
      formDrafts.read(to) === null
    ) {
      formDrafts.write(to, text);
      written.clear();
    }
    setHead(next);
  };

  const submit = async () => {
    if (!head || !ready) return;
    const dialog = shown.current;
    const sent = written.read();
    setBusy(true);
    try {
      const pr = await frontApi().openPr(head.threadId, repo, title, body, base);
      pushToast({
        title: t("open.opened", { repo: `${repo.owner}/${repo.repo}`, number: pr.summary.number }),
        variant: "success",
      });
      written.clear(sent);
      const here = dialog !== null && shown.current === dialog;
      if (here) close();
      onOpened(pr, here);
    } catch (cause) {
      pushToast({
        title: t("open.failed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setBusy(false);
    }
  };

  const first = threads[0];
  const refused = !first
    ? t("open.needsThread")
    : accounts.length === 0
      ? t("open.noAccount", { forge: forgeLabel(repo.forge) })
      : // The request names no account, so the daemon refuses to pick one of several.
        accounts.length > 1
        ? t("open.severalAccounts", { forge: forgeLabel(repo.forge) })
        : null;
  // Why an open dialog cannot go on; its text stays.
  const blocked = !head
    ? null
    : !ready
      ? t(first ? "open.moved" : "open.movedNoThread", { branch: head.branch })
      : refused;

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : close())}>
      <button
        type="button"
        className="q-btn secondary"
        disabled={refused !== null}
        title={refused ?? undefined}
        onClick={start}
      >
        <GitPullRequestIcon className="q-icon s14" aria-hidden /> {t("open.button")}
      </button>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("open.title", { branch: head?.branch ?? "" })}</DialogTitle>
          <DialogDescription>
            {t("open.description", { forge: forgeLabel(repo.forge) })}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {threads.length > 1 || (!ready && first) ? (
            <div className="q-field" style={{ display: "block" }}>
              <span className="t">{t("open.thread")}</span>
              <ChipSelect
                block
                label={t("open.thread")}
                placeholder={t("open.thread")}
                value={ready ? (head?.threadId ?? "") : ""}
                options={threadOptions(threads)}
                onChange={choose}
              />
            </div>
          ) : null}
          {blocked ? (
            <p className="q-field-error" role="alert">
              {blocked}
            </p>
          ) : null}
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("open.titleField")}</span>
            <input
              className="q-input"
              value={title}
              onChange={(event) => written.type({ title: event.target.value })}
              aria-label={t("open.titleLabel")}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("open.base")}</span>
            <input
              className="q-input"
              value={base}
              onChange={(event) => written.type({ base: event.target.value })}
              aria-label={t("open.base")}
            />
          </label>
          <label className="q-field" style={{ display: "block" }}>
            <span className="t">{t("open.descriptionField")}</span>
            <textarea
              className="q-input"
              rows={4}
              value={body}
              onChange={(event) => written.type({ body: event.target.value })}
              aria-label={t("open.descriptionLabel")}
            />
          </label>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={close}>
            {t("common:cancel")}
          </Button>
          <Button
            disabled={busy || blocked !== null || title.trim() === "" || base.trim() === ""}
            onClick={() => void submit()}
          >
            {busy ? t("open.submitting") : t("open.submit")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Stable ref callback: focuses the reply box the moment the user opens it. */
const focusOnMount = (element: HTMLElement | null) => element?.focus();

/** The diff lines a review thread is anchored to, quoted above its comments. */
function ThreadQuote({ thread, files }: { thread: ForgeReviewThread; files: ForgeFileDiff[] }) {
  const file = files.find((candidate) => candidate.path === thread.path);
  if (!file || thread.line === null) return null;
  const rows = parsePatch(file.patch).filter((row) => row.kind !== "hunk");
  const at = rows.findIndex((row) => (row.newLine ?? row.oldLine) === thread.line);
  if (at < 0) return null;
  const quoted = rows.slice(Math.max(0, at - 1), at + 1);
  return (
    <div className="q-hunk q-quote" role="presentation">
      {quoted.map((row) => (
        <div
          key={`${row.newLine ?? row.oldLine}:${row.kind}`}
          className={row.kind === "add" ? "q-ln a" : row.kind === "del" ? "q-ln d" : "q-ln"}
        >
          <span className="n">{row.newLine ?? row.oldLine ?? ""}</span>
          <span className="sg" aria-hidden>
            {row.kind === "add" ? "+" : row.kind === "del" ? "−" : " "}
          </span>
          <span className="q-cx">{row.text || " "}</span>
        </div>
      ))}
    </div>
  );
}

function PrDetail({
  repo,
  number,
  route,
  threads,
  repoThreads,
  defaultBranch,
  onBack,
  onOpenSettings,
  onOpenPr,
}: {
  repo: ForgeRepoRef;
  number: number;
  route: PrRoute;
  threads: ThreadSummary[];
  /** The threads that work in `repo`. */
  repoThreads: ThreadSummary[];
  defaultBranch: string | null;
  onBack: () => void;
  onOpenSettings: () => void;
  onOpenPr: (number: number) => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const isPhone = useIsPhone();
  const [pr, setPr] = useState<ForgePullRequest | null>(null);
  const [comments, setComments] = useState<ForgeCommentPage | null>(null);
  const [checks, setChecks] = useState<ForgeChecks | null>(null);
  const [commits, setCommits] = useState<ForgeCommits | null>(null);
  const [diffFiles, setDiffFiles] = useState<ForgeFileDiff[]>([]);
  const [diffPage, setDiffPage] = useState<ForgeDiffPage | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [loading, setLoading] = useState(true);
  /** Why the last read of the pull request failed; what is shown is from before. */
  const [error, setError] = useState<string | null>(null);
  /** It may be merged or closed by now: nobody has read it since. */
  const [inDoubt, setInDoubt] = useState(false);
  const [commentsLoading, setCommentsLoading] = useState(true);
  const [commentsError, setCommentsError] = useState<string | null>(null);
  const [diffInitialLoading, setDiffInitialLoading] = useState(true);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [commitsLoading, setCommitsLoading] = useState(true);
  const [commitsError, setCommitsError] = useState<string | null>(null);
  const [checksLoading, setChecksLoading] = useState(true);
  const [checksError, setChecksError] = useState<string | null>(null);
  // Bumped by every live checks update. A request that started before the
  // update carries an older generation, so its late answer (or failure) must
  // not overwrite the fresher snapshot the daemon pushed.
  const checksGeneration = useRef(0);
  const [tab, setTab] = useState<
    "conversation" | "guide" | "commits" | "checks" | "artifacts" | "files"
  >("conversation");
  // One nonce per request. A tab's Retry bumps only its own, so the PR header
  // and the checks stay on screen while that tab loads again.
  const [detailNonce, setDetailNonce] = useState(0);
  const [commentsNonce, setCommentsNonce] = useState(0);
  const [checksNonce, setChecksNonce] = useState(0);
  const [commitsNonce, setCommitsNonce] = useState(0);
  const [diffNonce, setDiffNonce] = useState(0);
  const [replyOpen, setReplyOpen] = useState<Record<string, boolean>>({});
  const machine = useApp((state) => state.focus);
  /** This pull request is on screen: a late answer opens nothing over another page. */
  const onScreen = useRef(false);
  useEffect(() => {
    onScreen.current = true;
    return () => {
      onScreen.current = false;
    };
  }, []);
  const [linkedThreads, setLinkedThreads] = useState<PrLinkedThread[]>([]);
  const [chosenThreadId, setChosenThreadId] = useState<string | null>(null);
  const [actions, setActions] = useState<ForgePrActions | null>(null);
  const [actionsError, setActionsError] = useState<string | null>(null);
  /** rein has no such actions for this forge, whatever the daemon can do elsewhere. */
  const [actionless, setActionless] = useState(false);
  const [actionsNonce, setActionsNonce] = useState(0);
  const checkingTries = useRef(0);
  /** The next read may show the head it finds: the first one, and one the person asked for. */
  const takeHead = useRef(true);
  /** Counts the reads of the pull request, so an older one never replaces a newer answer. */
  const detailRead = useRef(0);
  const reviewWhy = useId();
  const resolveWhy = useId();

  const api = usePrApi();
  const { capabilities } = route.access;
  // The page is mounted for one account, so this holds for its whole life.
  const { account, id: accountId, candidates } = route.account;
  // A saved id alone cannot confirm whose diff the daemon would return.
  const guideSource = account
    ? { machine: route.machine ?? route.front, accountId: account.account_id }
    : null;
  // The agent's own computer reads the pull request for it. This page does not
  // show which of several accounts there it would use, so one must be picked.
  const { frontAccount } = route;
  const handoffNeeds = !route.away
    ? null
    : frontAccount.candidates.length === 0
      ? t("route.handoffNeeds", { computer: route.frontName, forge: forgeLabel(repo.forge) })
      : frontAccount.status !== "ready" ||
          (frontAccount.candidates.length > 1 && !frontAccount.chosen)
        ? t("account.handoffChoose", { computer: route.frontName })
        : null;
  // An older daemon, or no account for the host: the page only reads.
  const canAct = route.client?.prActions === true && account !== undefined;
  // The side column merges, closes and reopens; the header has the rest.
  const panel = canAct && !actionless;
  const projects = useProjects((value) => value.projects);
  const startIn = useMemo(
    () => startFolder(repo, projects, repoThreads),
    [repo, projects, repoThreads],
  );
  const posting = draftPlace(accountId ?? "", "pull", repo, number);
  const drafts = useCommentDrafts(posting);
  // What is on its way outlives the page, by computer, account and number.
  const place = JSON.stringify([route.machine ?? machine, ...posting]);
  const writes = usePrWrites(place);
  const acting = writes.get("act") ?? null;
  const commentBusy = writes.has("comment");
  const rerunBusy = writes.has("rerun");
  const handoff = writes.get("hand") ?? null;
  const handBusy = handoff !== null;
  const commentDraft = drafts.read();
  const caps = capabilities.find((entry) => entry.forge === repo.forge)?.capabilities ?? null;
  const hosts = useApp((state) => state.hosts);
  // The threads that may get this PR: the ones linked to it, wherever they
  // work, then the ones in its repository.
  const agentThreads = useMemo(() => {
    const linked = linkedThreads
      .map((link) => threads.find((thread) => thread.thread_id === link.thread_id))
      .filter((thread) => thread !== undefined);
    return [...new Set([...linked, ...repoThreads])];
  }, [linkedThreads, threads, repoThreads]);
  // The person's choice, else a linked thread, else one on the PR's own
  // branch. Any other thread works on something else: it is only offered.
  const agentThread = useMemo(() => {
    const byId = (id: string | undefined) => agentThreads.find((thread) => thread.thread_id === id);
    const branch = pr?.summary.head_branch;
    return (
      byId(chosenThreadId ?? undefined) ??
      agentThreads.find((thread) =>
        linkedThreads.some((link) => link.thread_id === thread.thread_id),
      ) ??
      (branch && branch !== defaultBranch
        ? repoThreads.find((thread) => thread.branch === branch)
        : undefined) ??
      null
    );
  }, [agentThreads, chosenThreadId, linkedThreads, repoThreads, defaultBranch, pr]);

  const shownPr = useLatest(pr);
  useEffect(() => {
    void detailNonce;
    let cancelled = false;
    detailRead.current += 1;
    const read = detailRead.current;
    const current = () => !cancelled && read === detailRead.current;
    setLoading(true);
    // The first read gates the page; what a later one replaces stays on screen
    // until it answers. Every tab owns its own request, so one failed request
    // (a diff, a comment page) cannot hide the PR header and the checks.
    api()
      .getPr(repo, number, accountId)
      .then((detail) => {
        if (!current()) return;
        const shown = takeHead.current ? undefined : shownPr.current?.summary.head_sha;
        takeHead.current = false;
        setPr(shown === undefined ? detail : atHead(detail, shown));
        setError(null);
        setInDoubt(false);
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (!current()) return;
        setError(errorMessage(cause));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, detailNonce]);

  // Linked threads are their own read: a forge failure there must not hide the
  // PR header, and the reverse lookup can lag without the page looking broken.
  useEffect(() => {
    void detailNonce;
    let cancelled = false;
    frontApi()
      .prThreads(repo, number)
      .then((links) => {
        if (!cancelled) setLinkedThreads(links);
      })
      .catch(() => {
        if (!cancelled) setLinkedThreads([]);
      });
    return () => {
      cancelled = true;
    };
  }, [repo, number, detailNonce]);

  useEffect(() => {
    void commentsNonce;
    let cancelled = false;
    setCommentsLoading(true);
    api()
      .comments(repo, number, accountId)
      .then((page) => {
        if (cancelled) return;
        setComments(page);
        setCommentsError(null);
        setCommentsLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setCommentsError(errorMessage(cause));
        setCommentsLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, commentsNonce]);

  useEffect(() => {
    void checksNonce;
    let cancelled = false;
    const generation = checksGeneration.current;
    setChecksLoading(true);
    setChecksError(null);
    api()
      .checks(repo, number, accountId)
      .then((result) => {
        if (cancelled || generation !== checksGeneration.current) return;
        setChecks(result);
        setChecksLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled || generation !== checksGeneration.current) return;
        setChecksError(errorMessage(cause));
        setChecksLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, checksNonce]);

  useEffect(() => {
    void diffNonce;
    let cancelled = false;
    setDiffInitialLoading(true);
    setDiffError(null);
    api()
      .getDiff(repo, number, 1, null, accountId)
      .then((diff) => {
        if (cancelled) return;
        setDiffPage(diff);
        setDiffFiles(diff.files);
        setDiffInitialLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setDiffError(errorMessage(cause));
        setDiffInitialLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, diffNonce]);

  useEffect(() => {
    void commitsNonce;
    let cancelled = false;
    setCommitsLoading(true);
    setCommitsError(null);
    api()
      .commits(repo, number, accountId)
      .then((commitList) => {
        if (cancelled) return;
        setCommits(commitList);
        setCommitsLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setCommitsError(errorMessage(cause));
        setCommitsLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, commitsNonce]);

  // What the account can do depends on the head, the checks and the rules, so
  // it is read again after anything that may change it.
  useEffect(() => {
    void actionsNonce;
    void detailNonce;
    if (!canAct) return;
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    api()
      .prActions(repo, number, accountId)
      .then((result) => {
        if (cancelled) return;
        setActions(result);
        setActionless(false);
        setActionsError(null);
        // GitHub works mergeability out only once someone asks.
        if (result.merge.block !== "checking") {
          checkingTries.current = 0;
        } else if (checkingTries.current < CHECKING_RETRIES) {
          checkingTries.current += 1;
          retry = setTimeout(() => setActionsNonce((value) => value + 1), CHECKING_RETRY_MS);
        }
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        if (hasNoActions(cause)) setActionless(true);
        else setActionsError(errorMessage(cause));
      });
    return () => {
      cancelled = true;
      clearTimeout(retry);
    };
  }, [api, repo, number, accountId, canAct, actionsNonce, detailNonce]);

  // Live checks: the daemon broadcasts a transient update when a watched PR's
  // checks change, so the side column never needs to poll. A real update is
  // also what recovers the Checks tab from a failed load.
  //
  // An update does not say which account read it. Where another one could
  // have, it only tells that something changed, and the page's own account
  // reads the checks.
  const ownUpdates = candidates.length === 1;
  useEffect(() => {
    let closed = false;
    // Order account-specific reads by the notification that started them.
    // Only a successful update should invalidate the initial load.
    let latestRead = 0;
    const show = (next: ForgeChecks) => {
      checksGeneration.current += 1;
      setChecks(next);
      setChecksError(null);
      setChecksLoading(false);
    };
    const stop = route.client?.onEvent(({ event }) => {
      if (
        event.type !== "forge_checks_updated" ||
        !sameRepo(event.repo, repo) ||
        event.number !== number
      ) {
        return;
      }
      // A merge the checks held back may be possible now.
      setActionsNonce((value) => value + 1);
      if (ownUpdates) {
        show(event.checks);
        return;
      }
      const read = ++latestRead;
      api()
        .checks(repo, number, accountId)
        .then((next) => {
          if (!closed && read === latestRead) show(next);
        })
        .catch(() => {
          // What is on screen stays; its own request reports a failure.
        });
    });
    return () => {
      closed = true;
      stop?.();
    };
  }, [route.client, api, repo, number, accountId, ownUpdates]);

  /** Reads what did not load, for a connection that is back. */
  const readMissing = useLatest(() => {
    if (error !== null || inDoubt) setDetailNonce((value) => value + 1);
    if (commentsError !== null) setCommentsNonce((value) => value + 1);
    if (commitsError !== null) setCommitsNonce((value) => value + 1);
    if (diffError !== null) setDiffNonce((value) => value + 1);
  });
  // Pushed checks reach only a connection that read the PR (ADR-123), and an
  // update sent while the socket was down is gone. A reconnect reads the
  // checks again, so the page sees what changed meanwhile and the new
  // connection keeps the PR watched. What failed meanwhile is read again too:
  // nobody should have to press Retry for a connection that is back.
  useEffect(() => {
    return route.client?.onReady((info) => {
      if (!info.reconnected) return;
      setChecksNonce((value) => value + 1);
      setActionsNonce((value) => value + 1);
      readMissing.current();
    });
  }, [route.client]);

  // An answer is shown by the page that is open when it comes, which need not
  // be the one the write was sent from.
  const commentsReading = useLatest(commentsLoading);
  const [talkVersion, setTalkVersion] = useState(0);
  usePrOutcomes(place, ({ pr: after, comments: change, read = [], doubt }, slot) => {
    const shown = shownPr.current;
    if (after && shown) {
      detailRead.current += 1;
      setPr(atHead(after, shown.summary.head_sha));
      setError(null);
      setInDoubt(false);
      setLoading(false);
      // What could be done with an open one says nothing about a closed one.
      if (after.summary.state !== shown.summary.state) setActions(null);
    } else if (after || read.includes("pr")) {
      setDetailNonce((value) => value + 1);
    }
    if (doubt) setInDoubt(true);
    if (change) setComments((current) => (current ? change(current) : current));
    // A list asked for before the write may arrive without it.
    if (read.includes("comments") || (change && commentsReading.current)) {
      setCommentsNonce((value) => value + 1);
    }
    // Several requests at the forge, and a comment changes nothing in them.
    if (slot === "act") setActionsNonce((value) => value + 1);
    // What was posted here can be edited once the discussion is read again.
    else if (change) setTalkVersion((value) => value + 1);
  });

  /** Everything again, at the head the forge has now: the person asked. */
  const retryPage = () => {
    takeHead.current = true;
    setDetailNonce((value) => value + 1);
    setCommentsNonce((value) => value + 1);
    setChecksNonce((value) => value + 1);
    setCommitsNonce((value) => value + 1);
    setDiffNonce((value) => value + 1);
  };

  useRouteReturn(route.online, () => readMissing.current());

  // An action from the header changed the pull request: read it again, with
  // the page on screen. `code` also shows the commits it has now, which only
  // a change made here, or the person, may ask for.
  const refreshInPlace = useCallback((code: boolean) => {
    if (code) {
      takeHead.current = true;
      setCommitsNonce((value) => value + 1);
      setDiffNonce((value) => value + 1);
    }
    setChecksNonce((value) => value + 1);
    setDetailNonce((value) => value + 1);
  }, []);
  const onHeadMoved = useCallback(
    (ours: boolean) => {
      const theirs = !ours && shownPr.current?.summary.state !== "merged";
      // Someone else's commits wait for Show them. A daemon without the side
      // column's actions has no such button, so the page says it and shows them.
      if (theirs && panel) {
        setActionsNonce((value) => value + 1);
        return;
      }
      if (theirs) {
        pushToast({ title: t("lifecycle.moved"), description: t("lifecycle.movedBody") });
      }
      refreshInPlace(true);
    },
    [refreshInPlace, panel, t],
  );

  // A change to the discussion is read back in place too, without the loading
  // state that would hide what somebody is still typing in another thread.
  const onDiscussionWritten = useCallback((type: ForgePrWrite["type"]) => {
    if (["edit_comment", "resolve_thread", "submit_review"].includes(type)) {
      setCommentsNonce((value) => value + 1);
    }
    if (["edit", "set_labels", "set_reviewers", "submit_review"].includes(type)) {
      setDetailNonce((value) => value + 1);
    }
    // An approval or a resolved conversation can be what a merge waited for.
    setActionsNonce((value) => value + 1);
  }, []);
  const discussionAccount = pr && caps?.pull_request_review ? accountId : null;
  const discussion = usePrDiscussion({
    repo,
    number,
    accountId: discussionAccount,
    signal: `${pr?.summary.head_sha ?? ""} ${pr?.summary.state ?? ""} ${commentsNonce} ${talkVersion}`,
    onWritten: onDiscussionWritten,
  });
  const draftReview = useDraftReview(prKey(repo, number));
  /**
   * Sends one action for the commit this page shows. The daemon refuses it
   * when the head has moved; the next read of the actions then says so.
   */
  const act = async (action: ForgePrAction) => {
    const seen = pr?.summary.head_sha;
    if (!seen || !beginPrWrite(place, "act", actingName(action))) return;
    const words = action.type === "review" ? action.body : "";
    const settle = words === "" ? undefined : drafts.send(words);
    // Only these can leave the pull request merged, closed or open.
    const changesState = action.type !== "review" && action.type !== "resolve_thread";
    let outcome: PrOutcome = {};
    try {
      const { pr: after, notice } = await api().actOnPr(repo, number, seen, action, accountId);
      if (action.type === "resolve_thread") {
        outcome = {
          comments: (page) => ({
            ...page,
            threads: page.threads.map((thread) =>
              thread.thread_id === action.thread_id
                ? { ...thread, resolved: action.resolved }
                : thread,
            ),
          }),
        };
        return;
      }
      outcome = {
        ...(after ? { pr: after } : changesState ? { doubt: true } : {}),
        read: [...(after ? [] : ["pr" as const]), ...(settle ? ["comments" as const] : [])],
      };
      if (settle && notice === "comment_not_posted") {
        settle(false);
        pushToast({
          title: t("toast.reviewWithoutComment"),
          description: t("toast.reviewWithoutCommentBody"),
          variant: "info",
        });
        return;
      }
      settle?.(true);
      pushToast({
        title:
          notice === "still_merging"
            ? t("toast.stillMerging", { number, forge: forgeLabel(repo.forge) })
            : t(`toast.acted.${action.type === "review" ? action.verdict : action.type}`, {
                number,
              }),
        variant: "success",
      });
    } catch (cause) {
      settle?.(false);
      const { code } = toProtoError(cause);
      const refused = wasRefused(cause);
      if (!refused) {
        // The answer was lost, not the action: ask what the forge has now.
        outcome = { read: ["pr", "comments"], ...(changesState ? { doubt: true } : {}) };
      } else if (code === "conflict" || code === "not_found") {
        // Somebody else may have been faster.
        outcome = { read: ["pr"] };
      }
      pushToast({
        title: t(refused ? "toast.actFailed" : "toast.actUnknown", { number }),
        description: errorMessage(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, "act", outcome);
    }
  };

  const startOnPr = () => {
    const seen = pr?.summary.head_sha;
    if (!pr || !seen || !startIn) return;
    openNewThread({
      ...startIn,
      carry: {
        text: t("start.prompt"),
        pull: {
          repo,
          number,
          headSha: seen,
          title: pr.summary.title,
          ...(frontAccount.id ? { accountId: frontAccount.id } : {}),
        },
      },
      aside: true,
    });
  };

  const rerunFailed = async () => {
    if (!beginPrWrite(place, "rerun")) return;
    const generation = checksGeneration.current;
    try {
      const result = await api().rerunChecks(repo, number, accountId);
      if (generation !== checksGeneration.current) return;
      setChecks(result);
      pushToast({ title: t("toast.rerunStarted"), variant: "success" });
    } catch (cause) {
      if (generation !== checksGeneration.current) return;
      pushToast({
        title: t("toast.rerunFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, "rerun");
    }
  };

  const loadMoreDiff = async () => {
    if (!diffPage?.has_more || diffLoading) return;
    setDiffLoading(true);
    try {
      const next = await api().getDiff(repo, number, diffPage.page + 1, null, accountId);
      setDiffPage(next);
      setDiffFiles((current) => mergeDiffPages(current, next));
    } catch (cause) {
      pushToast({
        title: t("toast.diffMoreFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      setDiffLoading(false);
    }
  };

  const revision = pr ? prRevision(pr.summary) : "";
  const viewed = useViewedFiles(prKey(repo, number), revision);
  const jumpToFile = useDiffJump({
    active: tab === "files" && diffError === null,
    page: diffPage?.page ?? 0,
    hasMore: diffPage?.has_more ?? false,
    loading: diffInitialLoading || diffLoading,
    loadMore: loadMoreDiff,
  });
  const openFile = (path: string) => {
    viewed.setOpen(path, true);
    setTab("files");
    jumpToFile(path);
  };

  const submitReply = async (thread: ForgeReviewThread) => {
    const id = thread.thread_id;
    const body = drafts.read(id);
    if (!body.trim() || !beginPrWrite(place, `reply:${id}`)) return;
    const temporaryId = `tmp_${Date.now()}`;
    const inThread =
      (change: (items: ForgeReviewThread["comments"]) => ForgeReviewThread["comments"]) =>
      (page: ForgeCommentPage): ForgeCommentPage => ({
        ...page,
        threads: page.threads.map((item) =>
          item.thread_id === id ? { ...item, comments: change(item.comments) } : item,
        ),
      });
    const shown = inThread((items) => [
      ...items,
      {
        comment_id: temporaryId,
        thread_id: id,
        author: t("conversation.you"),
        body,
        created_at: new Date().toISOString(),
        updated_at: null,
        web_url: null,
        path: thread.path,
        line: thread.line,
        side: thread.side,
        in_reply_to: thread.comments.at(-1)?.comment_id ?? null,
      },
    ]);
    setComments((current) => (current ? shown(current) : current));
    const settle = drafts.send(body, id);
    let outcome: PrOutcome = {};
    try {
      const comment = await api().reply(
        repo,
        number,
        caps?.nested_replies === false ? null : id,
        thread.comments.at(-1)?.comment_id ?? id,
        body,
        accountId,
      );
      settle(true);
      outcome = {
        comments: inThread((items) => appendComment(removeComment(items, temporaryId), comment)),
      };
    } catch (cause) {
      settle(false);
      outcome = {
        comments: inThread((items) => removeComment(items, temporaryId)),
        // It may be there already: show the comments before it is posted again.
        ...(cause instanceof WriteUnconfirmedError ? { read: ["comments"] } : {}),
      };
      pushToast({
        title: t("toast.replyFailed"),
        description: errorMessage(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, `reply:${id}`, outcome);
    }
  };

  const submitComment = async () => {
    const body = commentDraft;
    if (!body.trim() || !comments || acting !== null || !beginPrWrite(place, "comment")) return;
    const temporaryId = `tmp_${Date.now()}`;
    const optimistic: ForgeComment = {
      comment_id: temporaryId,
      author: t("conversation.you"),
      body,
      created_at: new Date().toISOString(),
      updated_at: null,
      web_url: null,
    };
    setComments({ ...comments, comments: appendComment(comments.comments, optimistic) });
    const settle = drafts.send(body);
    let outcome: PrOutcome = {};
    try {
      const comment = await api().comment(repo, number, body, accountId);
      settle(true);
      outcome = {
        comments: (page) => ({
          ...page,
          comments: appendComment(removeComment(page.comments, temporaryId), comment),
        }),
      };
    } catch (cause) {
      settle(false);
      outcome = {
        comments: (page) => ({ ...page, comments: removeComment(page.comments, temporaryId) }),
        // It may be there already: show the comments before it is posted again.
        ...(cause instanceof WriteUnconfirmedError ? { read: ["comments"] } : {}),
      };
      pushToast({
        title: t("toast.commentFailed"),
        description: errorMessage(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, "comment", outcome);
    }
  };

  const handToAgent = async (thread: ForgeReviewThread | null) => {
    if (!agentThread) {
      pushToast({
        title: t("toast.openThreadFirst"),
        description: t("toast.openThreadFirstBody"),
        variant: "error",
      });
      return;
    }
    if (!beginPrWrite(place, "hand", thread?.thread_id ?? "general")) return;
    try {
      const result = await frontApi().handToAgent(
        repo,
        number,
        agentThread.thread_id,
        {
          host: agentThread.host,
          harness: agentThread.harness,
          model: agentThread.model,
          workspace_path: agentThread.workspace_path,
        },
        frontAccount.id,
        thread?.thread_id ?? null,
      );
      const here = onScreen.current;
      const open = () => openThread(stableThreadId(result.thread_id, machine));
      pushToast({
        title: t("toast.handed", { number, title: agentThread.title }),
        description: t("toast.handedBody"),
        variant: "success",
        ...(here ? {} : { action: { label: t("toast.openThread"), onClick: open } }),
      });
      if (here) open();
    } catch (cause) {
      pushToast({
        title: t("toast.handFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, "hand");
    }
  };

  // Once it was read it stays on screen, whatever a later read says.
  if (!pr && loading) {
    return (
      <main className="q-main" aria-label={t("detail.label")}>
        <PhoneBackBar label={t("title")} ariaLabel={t("detail.back")} onBack={onBack} />
        <header className="q-page-head q-pr-head">
          <div className="q-skel-wait flex flex-1 flex-col gap-2" aria-hidden="true">
            <Skeleton width={320} height={16} />
            <Skeleton width={180} height={9} />
          </div>
        </header>
        <LoadingState className="q-page" label={t("loading")}>
          <div style={{ maxWidth: 860, margin: "0 auto", padding: "24px 32px" }}>
            <SkeletonText lines={4} />
            <TabSkeleton kind="comments" />
          </div>
        </LoadingState>
      </main>
    );
  }

  if (!pr) {
    return (
      <main className="q-main" aria-label={t("detail.label")}>
        <div className="q-page">
          <div className="q-center-empty">
            <div className="q-empty w-105">
              <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
              <h3>{t("detail.failed")}</h3>
              <p>{error ?? t("detail.noDetail")}</p>
              <div className="flex gap-1.5 justify-center">
                <button type="button" className="q-btn secondary" onClick={onBack}>
                  {t("detail.back")}
                </button>
                <button type="button" className="q-btn secondary" onClick={retryPage}>
                  {t("common:retry")}
                </button>
              </div>
            </div>
          </div>
        </div>
      </main>
    );
  }

  const state = inDoubt
    ? ({ label: t("detail.stateUnknown"), tone: "" } as const)
    : stateLabel(pr.summary.state);
  const mergeable = inDoubt ? null : mergeableLabel(pr.mergeable);
  const unresolved = comments?.threads.filter((thread) => !thread.resolved).length ?? 0;
  const passed = checks?.passed ?? 0;
  const total = checks?.total ?? 0;
  const moved = actions !== null && actions.head_sha !== pr.summary.head_sha;
  // Nothing is offered for commits the page does not show.
  const offered = panel && !moved && !inDoubt ? actions : null;
  const reasonWords = { forge: forgeLabel(repo.forge), base: pr.summary.base_branch };
  const resolveBlock = offered ? blockReason(offered.resolve_threads.block, reasonWords) : null;
  const startBlock = offered
    ? (blockReason(offered.start.block, reasonWords) ??
      handoffNeeds ??
      (startIn ? null : t("start.needsProject")))
    : null;
  /** The discussion's own tools know this conversation, and say so per thread. */
  const resolvesItself = ({ thread_id: id }: ForgeReviewThread) =>
    discussion.tools !== null &&
    (discussion.tools.resolvable_threads.includes(id) ||
      discussion.tools.reopenable_threads.includes(id));

  return (
    <main className="q-main" aria-label={t("detail.label")}>
      {isPhone ? (
        <div className="q-ph-nav">
          <PhoneBackButton label={t("title")} ariaLabel={t("detail.back")} onClick={onBack} />
          <span className="ttl" />
          <span className="q-ph-nav-actions" />
        </div>
      ) : null}
      <header className="q-page-head q-pr-head">
        <div className="flex-1 min-w-0">
          {isPhone ? null : (
            <nav className="q-crumb" aria-label={t("detail.breadcrumb")}>
              <button type="button" className="q-crumb-link" onClick={onBack}>
                {t("title")}
              </button>
              <span className="q-sep" aria-hidden>
                /
              </span>
              <span>
                {repo.owner}/{repo.repo}
              </span>
              <span className="q-sep" aria-hidden>
                /
              </span>
              <span aria-current="page">#{number}</span>
            </nav>
          )}
          <SubjectTitle
            discussion={discussion}
            title={pr.summary.title}
            number={number}
            style={isPhone ? undefined : { fontSize: 16, lineHeight: "22px" }}
          />
          {isPhone ? (
            // On a phone the line flows as text. Each "·" is held to the item
            // before it by a no-break space, so a wrapped line never starts
            // with a separator.
            <p className="q-muted q-pr-meta-flow">
              <span className={`q-badge ${state.tone}`}>{state.label}</span>{" "}
              <span className="mono">{pr.summary.head_branch}</span>
              {"\u00a0→ "}
              <span className="mono">{pr.summary.base_branch}</span>
              {[
                ["commits", t("detail.commits", { count: pr.commits })],
                [
                  "opened",
                  isNow(pr.created_at)
                    ? t("detail.openedByNow", { author: pr.summary.author })
                    : t("detail.openedBy", {
                        author: pr.summary.author,
                        when: formatRelativeTime(pr.created_at),
                      }),
                ],
                [
                  "forge",
                  t("detail.onForge", {
                    repo: `${repo.owner}/${repo.repo}`,
                    forge: forgeLabel(repo.forge),
                  }),
                ],
              ].map(([key, item]) => (
                <span key={key}>
                  {"\u00a0· "}
                  {item}
                </span>
              ))}
            </p>
          ) : (
            <div className="q-muted q-pr-meta">
              <span className={`q-badge ${state.tone}`} style={{ height: 18 }}>
                {state.label}
              </span>
              <span className="mono text-xs">{pr.summary.head_branch}</span> →{" "}
              <span className="mono text-xs">{pr.summary.base_branch}</span> ·{" "}
              {t("detail.commits", { count: pr.commits })} ·{" "}
              {isNow(pr.created_at)
                ? t("detail.openedByNow", { author: pr.summary.author })
                : t("detail.openedBy", {
                    author: pr.summary.author,
                    when: formatRelativeTime(pr.created_at),
                  })}{" "}
              ·{" "}
              {t("detail.onForge", {
                repo: `${repo.owner}/${repo.repo}`,
                forge: forgeLabel(repo.forge),
              })}
            </div>
          )}
          <RouteNote route={route} />
        </div>
        {account && caps?.pull_request_actions ? (
          <StackMenu
            summary={pr.summary}
            accountId={account.account_id}
            onOpenPr={onOpenPr}
            onChanged={() => refreshInPlace(true)}
          />
        ) : null}
        {account && caps?.pull_request_actions ? (
          <PrActions
            summary={pr.summary}
            accountId={account.account_id}
            signal={`${pr.summary.updated_at} ${pr.summary.state} ${checks?.state ?? ""}`}
            {...(panel ? { elsewhere: PANEL_ACTIONS } : {})}
            held={acting !== null || inDoubt}
            begin={(action) => beginPrWrite(place, "act", action)}
            end={(action, cause) =>
              endPrWrite(place, "act", {
                read: ["pr"],
                ...(CHANGES_STATE.has(action) && !(cause && wasRefused(cause))
                  ? { doubt: true }
                  : {}),
              })
            }
            onChanged={(action) => refreshInPlace(action === "update_branch")}
            onHeadMoved={onHeadMoved}
            onOpenPr={onOpenPr}
          />
        ) : null}
        <a
          className="q-btn secondary"
          href={pr.summary.web_url}
          target="_blank"
          rel="noopener noreferrer"
        >
          <ExternalLinkIcon className="q-icon s14" aria-hidden />
          {t("detail.openOn", { forge: forgeLabel(repo.forge) })}
        </a>
      </header>

      <div className="q-page">
        {error && !loading ? (
          <p className="q-pr-stale" role="alert">
            {t("detail.notRead", { number })} {error}{" "}
            <button
              type="button"
              className="q-link"
              onClick={() => setDetailNonce((value) => value + 1)}
            >
              {t("common:retry")}
            </button>
          </p>
        ) : null}
        <div className="q-pr-cols">
          <div className="q-pr-main">
            <Tabs
              className="mb-5 border-b border-border"
              value={tab}
              onValueChange={(value) => {
                if (value) setTab(value as typeof tab);
              }}
            >
              <TabsList aria-label={t("tabs.label")} className="-mb-px gap-5 overflow-x-auto">
                <TabsTab value="conversation">
                  {t("tabs.conversation")}
                  <TabsCount>
                    {formatNumber((comments?.comments.length ?? 0) + unresolved)}
                  </TabsCount>
                </TabsTab>
                <TabsTab value="guide">{t("tabs.guide")}</TabsTab>
                <TabsTab value="commits">
                  {t("tabs.commits")}
                  <TabsCount>{formatNumber(commits?.commits.length ?? pr.commits)}</TabsCount>
                </TabsTab>
                <TabsTab value="checks">
                  {t("tabs.checks")}
                  <TabsCount>{formatNumber(total)}</TabsCount>
                </TabsTab>
                {caps?.pull_request_artifacts ? (
                  <TabsTab value="artifacts">{t("tabs.artifacts")}</TabsTab>
                ) : null}
                <TabsTab value="files">
                  {t("tabs.files")}
                  <TabsCount title={pr.changed_files_known ? undefined : t("tabs.filesUnknown")}>
                    {pr.changed_files_known ? formatNumber(pr.changed_files) : "—"}
                  </TabsCount>
                </TabsTab>
              </TabsList>
            </Tabs>

            {tab === "conversation" ? (
              <>
                <div className="q-cmt" style={{ paddingTop: 0 }}>
                  <div className="q-cmt-h">
                    <EntityAvatar
                      seed={userSeed(pr.summary.author)}
                      kind="user"
                      label={pr.summary.author}
                      size={18}
                    />
                    <b>{pr.summary.author}</b> · {formatAge(pr.created_at)}
                  </div>
                  <SubjectText
                    discussion={discussion}
                    subject={{ type: "pull_request" }}
                    text={pr.body}
                    empty={<p className="q-faint">{t("conversation.noDescription")}</p>}
                  />
                </div>

                {!comments && commentsLoading ? (
                  <TabLoading kind="comments" label={t("conversation.loading")} />
                ) : !comments && commentsError ? (
                  <TabError
                    title={t("conversation.failed")}
                    message={commentsError}
                    onRetry={() => setCommentsNonce((value) => value + 1)}
                  />
                ) : (
                  <>
                    {comments?.comments.map((comment) => (
                      <div className="q-cmt" key={comment.comment_id}>
                        <div className="q-cmt-h">
                          <EntityAvatar
                            seed={userSeed(comment.author)}
                            kind="user"
                            label={comment.author}
                            size={18}
                          />
                          <b>{comment.author}</b> · {formatAge(comment.created_at)}
                          {comment.comment_id.startsWith("tmp_") ? (
                            <span className="q-faint"> · {t("conversation.sending")}</span>
                          ) : null}
                        </div>
                        <SubjectText
                          discussion={discussion}
                          subject={{ type: "comment", comment_id: comment.comment_id }}
                          text={comment.body}
                        />
                      </div>
                    ))}

                    {resolveBlock && comments?.threads.some((thread) => !resolvesItself(thread)) ? (
                      <p id={resolveWhy} className="q-pr-why">
                        {t("actions.resolveBlocked", { reason: resolveBlock })}
                      </p>
                    ) : null}
                    {comments?.threads.map((thread) => (
                      <div className="q-cmt" key={thread.thread_id}>
                        <div className="q-cmt-h">
                          <MessageSquareIcon className="q-icon s14 q-faint" aria-hidden />
                          <span className="q-mono">
                            {thread.path}
                            {thread.line !== null
                              ? ` · ${t("conversation.line", { line: thread.line })}`
                              : ""}
                          </span>
                          {thread.resolved ? (
                            <span className="q-badge ok" style={{ height: 18 }}>
                              {t("conversation.resolved")}
                            </span>
                          ) : (
                            <span className="q-faint">{t("conversation.unresolved")}</span>
                          )}
                          {thread.outdated ? (
                            <span className="q-faint">· {t("conversation.outdated")}</span>
                          ) : null}
                        </div>
                        <ThreadQuote thread={thread} files={diffFiles} />
                        {thread.comments.map((comment) => (
                          <div className="mb-2.5" key={comment.comment_id}>
                            <div className="q-cmt-h" style={{ marginBottom: 2 }}>
                              {/* The same avatar as the conversation's comments, so
                                  every author name starts on one column. */}
                              <EntityAvatar
                                seed={userSeed(comment.author)}
                                kind="user"
                                label={comment.author}
                                size={18}
                              />
                              <b>{comment.author}</b> · {formatAge(comment.created_at)}
                              {comment.comment_id.startsWith("tmp_") ? (
                                <span className="q-faint"> · {t("conversation.sending")}</span>
                              ) : null}
                            </div>
                            <SubjectText
                              discussion={discussion}
                              subject={{ type: "review_comment", comment_id: comment.comment_id }}
                              text={comment.body}
                            />
                          </div>
                        ))}
                        {replyOpen[thread.thread_id] || drafts.read(thread.thread_id) !== "" ? (
                          <div className="q-cmt-reply">
                            <textarea
                              className="q-input"
                              rows={2}
                              // A draft kept from before does not take the focus.
                              ref={replyOpen[thread.thread_id] ? focusOnMount : undefined}
                              placeholder={
                                thread.comments.at(-1)?.author
                                  ? t("conversation.replyTo", {
                                      name: thread.comments.at(-1)?.author,
                                    })
                                  : t("conversation.replyToReview")
                              }
                              value={drafts.read(thread.thread_id)}
                              onChange={(event) =>
                                drafts.write(event.target.value, thread.thread_id)
                              }
                              aria-label={t("conversation.replyLabel", { path: thread.path })}
                            />
                            <div className="q-cmt-a">
                              <button
                                type="button"
                                className="q-btn primary"
                                disabled={
                                  drafts.read(thread.thread_id).trim() === "" ||
                                  writes.has(`reply:${thread.thread_id}`)
                                }
                                onClick={() => void submitReply(thread)}
                              >
                                {writes.has(`reply:${thread.thread_id}`)
                                  ? t("conversation.sendingReply")
                                  : t("conversation.sendReply")}
                              </button>
                              <button
                                type="button"
                                className="q-btn ghost"
                                onClick={() => {
                                  setReplyOpen((current) => ({
                                    ...current,
                                    [thread.thread_id]: false,
                                  }));
                                  drafts.write("", thread.thread_id);
                                }}
                              >
                                {t("common:cancel")}
                              </button>
                            </div>
                          </div>
                        ) : null}
                        <div className="q-cmt-a">
                          <button
                            type="button"
                            className="q-btn secondary"
                            onClick={() =>
                              setReplyOpen((current) => ({ ...current, [thread.thread_id]: true }))
                            }
                          >
                            <MessageSquareIcon className="q-icon s14" aria-hidden />
                            {t("conversation.reply")}
                          </button>
                          {resolvesItself(thread) ? (
                            <ResolveThread discussion={discussion} threadId={thread.thread_id} />
                          ) : offered && offered.resolve_threads.block !== "not_applicable" ? (
                            <button
                              type="button"
                              className="q-btn secondary"
                              disabled={acting !== null || !offered.resolve_threads.available}
                              aria-describedby={resolveBlock ? resolveWhy : undefined}
                              onClick={() =>
                                void act({
                                  type: "resolve_thread",
                                  thread_id: thread.thread_id,
                                  resolved: !thread.resolved,
                                })
                              }
                            >
                              {thread.resolved
                                ? t("conversation.unresolve")
                                : t("conversation.resolve")}
                            </button>
                          ) : null}
                          <button
                            type="button"
                            className="q-btn secondary"
                            disabled={handBusy || !agentThread || handoffNeeds !== null}
                            title={
                              handoffNeeds ??
                              (agentThread
                                ? t("conversation.sendTo", { title: agentThread.title })
                                : agentThreads.length > 0
                                  ? t("side.chooseThread")
                                  : t("conversation.needsThread"))
                            }
                            onClick={() => void handToAgent(thread)}
                          >
                            <HandIcon className="q-icon s14" aria-hidden />
                            {handoff === thread.thread_id
                              ? t("conversation.handing")
                              : t("conversation.handToAgent")}
                          </button>
                        </div>
                      </div>
                    ))}

                    {comments && commentsError && !commentsLoading ? (
                      <p className="q-pr-why" role="status">
                        {t("conversation.notRead")} {commentsError}{" "}
                        <button
                          type="button"
                          className="q-link"
                          onClick={() => setCommentsNonce((value) => value + 1)}
                        >
                          {t("common:retry")}
                        </button>
                      </p>
                    ) : null}
                    <div className="mt-4">
                      <div className="q-composer">
                        <textarea
                          aria-label={t("conversation.commentOn", { number })}
                          placeholder={t("conversation.commentOn", { number })}
                          value={commentDraft}
                          onChange={(event) => drafts.write(event.target.value)}
                          onKeyDown={(event) => {
                            if (
                              event.key === "Enter" &&
                              (event.metaKey || event.ctrlKey) &&
                              !event.shiftKey &&
                              !event.altKey &&
                              !isImeKey(event)
                            ) {
                              event.preventDefault();
                              void submitComment();
                            }
                          }}
                        />
                        <div className="q-comp-f q-pr-comp-f">
                          <span className="q-pr-comp-note">
                            {account && candidates.length > 1
                              ? t("conversation.postsToAs", {
                                  forge: forgeLabel(repo.forge),
                                  username: accountName(account),
                                })
                              : t("conversation.postsTo", { forge: forgeLabel(repo.forge) })}
                          </span>
                          <span className="grow" />
                          {offered ? (
                            <ReviewButtons
                              actions={offered}
                              acting={acting}
                              disabled={commentBusy}
                              body={commentDraft.trim()}
                              why={reviewWhy}
                              onAct={(action) => void act(action)}
                            />
                          ) : null}
                          <button
                            type="button"
                            className="q-btn primary"
                            disabled={commentDraft.trim() === "" || commentBusy || acting !== null}
                            onClick={() => void submitComment()}
                          >
                            <MessageSquareTextIcon className="q-icon s14" aria-hidden />
                            {commentBusy ? t("conversation.posting") : t("conversation.comment")}
                          </button>
                        </div>
                      </div>
                      {offered ? (
                        <BlockReasons
                          id={reviewWhy}
                          pr={pr.summary}
                          blocks={[offered.approve.block, offered.request_changes.block]}
                          hint={
                            offered.request_changes.available && commentDraft.trim() === ""
                              ? t("actions.requestNeedsBody")
                              : null
                          }
                        />
                      ) : null}
                    </div>
                  </>
                )}
              </>
            ) : null}

            {tab === "guide" ? (
              guideSource ? (
                <GuidePanel
                  repo={repo}
                  number={number}
                  source={guideSource}
                  head={pr.summary.head_sha}
                  revision={revision}
                  files={diffFiles}
                  viewed={viewed}
                  thread={agentThread}
                  onJump={openFile}
                />
              ) : (
                <p className="q-muted" role="status">
                  {t("guide.needsAccount")}
                </p>
              )
            ) : null}

            {tab === "commits" ? (
              <div>
                {commitsLoading ? (
                  <TabLoading kind="commits" label={t("commits.loading")} />
                ) : commitsError ? (
                  <TabError
                    title={t("commits.failed")}
                    message={commitsError}
                    onRetry={() => setCommitsNonce((value) => value + 1)}
                  />
                ) : commits && commits.commits.length > 0 ? (
                  <>
                    {commits.commits.map((commit) => (
                      <div className="q-commit" key={commit.sha}>
                        <div className="grow">
                          <div className="t">{commit.title}</div>
                          <div className="s">
                            {commit.author_login ?? commit.author}
                            {commit.authored_at ? ` · ${formatAge(commit.authored_at)}` : ""}
                          </div>
                        </div>
                        {commit.web_url ? (
                          <a
                            className="q-mono q-commit-sha"
                            href={commit.web_url}
                            target="_blank"
                            rel="noopener noreferrer"
                            title={t("commits.openCommit")}
                          >
                            {shortSha(commit.sha)}
                          </a>
                        ) : (
                          <span className="q-mono q-faint">{shortSha(commit.sha)}</span>
                        )}
                      </div>
                    ))}
                    {commits.truncated ? (
                      <p className="q-faint" style={{ fontSize: 12, marginTop: 10 }}>
                        {t("commits.truncated", {
                          count: commits.commits.length,
                          forge: forgeLabel(repo.forge),
                        })}
                      </p>
                    ) : null}
                  </>
                ) : (
                  <div className="q-empty">
                    <h3>{t("commits.none")}</h3>
                    <p>{t("commits.noneBody")}</p>
                  </div>
                )}
              </div>
            ) : null}

            {tab === "checks" ? (
              <div>
                {checksLoading ? (
                  <TabLoading kind="checks" label={t("checks.loading")} />
                ) : checksError ? (
                  <TabError
                    title={t("checks.failed")}
                    message={checksError}
                    onRetry={() => setChecksNonce((value) => value + 1)}
                  />
                ) : checks ? (
                  <>
                    <div className="q-muted mb-2.5">
                      {checksLabel(checks.state, checks.passed, checks.total)} ·{" "}
                      <span className="q-mono">{checks.head_sha.slice(0, 8)}</span>
                    </div>
                    {keyedChecks(checks.checks).map(({ check, key }) => (
                      <div className="q-chk" key={key}>
                        <CheckIcon status={check.status} />
                        <span className="grow">
                          {check.name}
                          {requiredMark(check) ? (
                            <span className="q-faint"> · {requiredMark(check)}</span>
                          ) : null}
                        </span>
                        {check.description ? (
                          <span className="q-faint">{check.description}</span>
                        ) : null}
                        <span className="q-faint num">{duration(check.duration_ms)}</span>
                        {check.details_url ? (
                          // A real link: the desktop shell hands `target=_blank`
                          // clicks to the OS browser, but drops `window.open`.
                          <a
                            className="q-btn ghost"
                            href={check.details_url}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            {t("checks.viewLog")}
                          </a>
                        ) : null}
                      </div>
                    ))}
                    <ChecksActions
                      checks={checks}
                      busy={rerunBusy}
                      onRerun={rerunFailed}
                      showLog={false}
                    />
                  </>
                ) : (
                  <div className="q-empty">
                    <h3>{t("checks.none")}</h3>
                    <p>{t("checks.noneBody")}</p>
                  </div>
                )}
              </div>
            ) : null}

            {tab === "artifacts" ? (
              <PrArtifacts
                repo={repo}
                number={number}
                accountId={accountId}
                head={pr.summary.head_sha ?? null}
                commits={commits?.commits ?? []}
              />
            ) : null}

            {tab === "files" ? (
              <div>
                {diffInitialLoading ? (
                  <TabLoading kind="files" label={t("files.loading")} />
                ) : (
                  <>
                    {diffError ? (
                      <TabError
                        title={t("files.failed")}
                        message={diffError}
                        onRetry={() => setDiffNonce((value) => value + 1)}
                      />
                    ) : null}
                    {!diffError ? (
                      <>
                        {guideSource ? (
                          <GuideBar
                            repo={repo}
                            number={number}
                            source={guideSource}
                            head={pr.summary.head_sha}
                            revision={revision}
                            files={diffFiles}
                            onJump={openFile}
                            onOpenGuide={() => setTab("guide")}
                          />
                        ) : null}
                        <ViewedProgress
                          files={diffFiles}
                          more={diffPage?.has_more ?? false}
                          viewed={viewed}
                        />
                        <div className="mb-2.5">
                          <ReviewButton
                            discussion={discussion}
                            draft={draftReview}
                            head={pr.summary.head_sha}
                            files={diffFiles}
                            more={diffPage?.has_more ?? false}
                            onOpenFile={openFile}
                          />
                        </div>
                      </>
                    ) : null}
                    {!diffError
                      ? diffFiles.map((file) => {
                          const { directory, name } = splitPath(file.path);
                          const rows = parsePatch(file.patch);
                          return (
                            <div
                              key={file.path}
                              id={diffFileId(file.path)}
                              className="q-dfile"
                              tabIndex={-1}
                            >
                              <div className="q-dfile-h">
                                <span className="p q-mono">
                                  <span className="q-faint">{directory}</span>
                                  {name}
                                </span>
                                <span className="grow" />
                                <span className="q-num q-pm">
                                  <span className="q-add">+{file.additions}</span>{" "}
                                  <span className="q-del">−{file.deletions}</span>
                                </span>
                                <FileViewed file={file} viewed={viewed} />
                              </div>
                              {viewed.folded(file) ? null : rows.length > 0 ? (
                                <DiffLines
                                  file={file}
                                  rows={rows}
                                  draft={draftReview}
                                  head={
                                    discussion.tools?.verdicts.length ? pr.summary.head_sha : null
                                  }
                                />
                              ) : (
                                <div className="q-hunk">
                                  <div className="hh">
                                    {file.binary
                                      ? t("files.binary")
                                      : file.truncated
                                        ? t("files.truncated")
                                        : t("files.noPatch")}
                                  </div>
                                </div>
                              )}
                            </div>
                          );
                        })
                      : null}
                    {diffLoading && !diffInitialLoading ? (
                      <TabLoading kind="files" label={t("files.loading")} />
                    ) : diffPage?.has_more && !diffError ? (
                      <div className="py-3 px-0">
                        <button
                          type="button"
                          className="q-btn secondary"
                          disabled={diffLoading}
                          onClick={() => void loadMoreDiff()}
                        >
                          {t("files.loadMore")}
                        </button>
                      </div>
                    ) : null}
                  </>
                )}
              </div>
            ) : null}
          </div>

          <aside className="q-pr-side">
            {mergeable ||
            pr.labels.length > 0 ||
            discussion.tools?.can_label ||
            (panel && (inDoubt ? loading : pr.summary.state !== "merged")) ? (
              <div className="q-side-sec">
                {mergeable ? (
                  <h3>
                    <span>{t("side.merge")}</span>
                    <span className={mergeable.tone === "ok" ? "q-ok" : "q-warn"}>
                      {mergeable.label}
                    </span>
                  </h3>
                ) : null}
                {panel ? (
                  <PrActionsPanel
                    pr={pr.summary}
                    actions={actions}
                    checks={checks}
                    error={actionsError}
                    moved={moved}
                    doubt={inDoubt ? (loading ? "reading" : "failed") : null}
                    acting={acting}
                    onAct={(action) => void act(action)}
                    onReload={retryPage}
                    onRetry={() => setActionsNonce((value) => value + 1)}
                  />
                ) : null}
                {pr.labels.length > 0 ? (
                  <div className="q-pr-labels">
                    {pr.labels.map((label) => (
                      <span key={label.name} className="q-badge" style={{ height: 18 }}>
                        {label.name}
                      </span>
                    ))}
                  </div>
                ) : null}
                <LabelPicker
                  discussion={discussion}
                  repo={repo}
                  number={number}
                  accountId={discussionAccount}
                  labels={pr.labels}
                />
              </div>
            ) : null}
            <div className="q-side-sec" hidden={tab === "checks"}>
              <h3>
                <span>{t("side.checks")}</span>
                <span>
                  {checksLoading
                    ? null
                    : checks
                      ? t("side.passedOf", {
                          passed: formatNumber(passed),
                          total: formatNumber(total),
                        })
                      : t("common:unknown")}
                </span>
              </h3>
              {checksLoading ? (
                <LoadingState label={t("checks.loading")}>
                  {PR_SKEL_WIDTHS.slice(0, 3).map((width) => (
                    <div className="q-chk" key={width}>
                      <Skeleton shape="circle" width={14} height={14} />
                      <span className="grow">
                        <Skeleton width={width} height={10} />
                      </span>
                    </div>
                  ))}
                </LoadingState>
              ) : checks && checks.checks.length > 0 ? (
                keyedChecks(checks.checks.slice(0, 8)).map(({ check, key }) => (
                  <div className="q-chk" key={key}>
                    <CheckIcon status={check.status} />
                    <span className="grow">
                      {check.name}
                      {requiredMark(check) ? (
                        <span className="q-faint"> · {requiredMark(check)}</span>
                      ) : null}
                    </span>
                    <span className="q-faint num">{duration(check.duration_ms)}</span>
                  </div>
                ))
              ) : (
                <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                  {checksError ? t("side.checksFailed") : t("side.noChecks")}
                </p>
              )}
              {checks && checks.checks.length > 0 ? (
                <ChecksActions checks={checks} busy={rerunBusy} onRerun={rerunFailed} />
              ) : null}
            </div>
            <div className="q-side-sec">
              <h3>
                <span>{t("side.reviews")}</span>
              </h3>
              {pr.reviewers.length === 0 ? (
                <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                  {t("side.noReviews")}
                </p>
              ) : (
                pr.reviewers.map((review) => (
                  <div className="q-chk" key={review.author}>
                    <EntityAvatar
                      seed={userSeed(review.author)}
                      kind="user"
                      label={review.author}
                      size={14}
                    />
                    <span className="grow">{review.author}</span>
                    <span
                      className={
                        review.state === "changes_requested"
                          ? "q-warn"
                          : review.state === "approved"
                            ? "q-ok"
                            : "q-faint"
                      }
                      style={{ fontSize: 12 }}
                    >
                      {t(`side.reviewState.${review.state}`)}
                    </span>
                  </div>
                ))
              )}
              <ReviewerPicker
                discussion={discussion}
                repo={repo}
                number={number}
                accountId={discussionAccount}
                reviews={pr.reviewers}
              />
              <DiscussionError discussion={discussion} />
              <div className="mt-2">
                <ReviewButton
                  discussion={discussion}
                  draft={draftReview}
                  head={pr.summary.head_sha}
                  files={diffFiles}
                  more={diffPage?.has_more ?? false}
                  onOpenFile={openFile}
                />
              </div>
            </div>
            <div className="q-side-sec">
              <h3>
                <span>{t("side.linkedThreads")}</span>
              </h3>
              {linkedThreads.length === 0 ? (
                <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                  {t("side.noLinkedThreads")}
                </p>
              ) : (
                linkedThreads.map((link) => {
                  const thread = threads.find((item) => item.thread_id === link.thread_id);
                  return (
                    <button
                      type="button"
                      className="q-chk"
                      key={link.thread_id}
                      style={{ width: "100%", textAlign: "left" }}
                      onClick={() => openThread(link.thread_id)}
                    >
                      {thread ? (
                        <AgentGlyph
                          glyph={glyphForThread(thread, hosts[thread.host]?.online ?? false)}
                          size={14}
                        />
                      ) : null}
                      <span className="grow">{link.title}</span>
                      {link.watching ? (
                        <EyeIcon
                          className="q-icon s14 q-faint"
                          strokeWidth={1.5}
                          aria-label={t("side.watching")}
                        />
                      ) : null}
                    </button>
                  );
                })
              )}
            </div>
            <div className="q-side-sec" style={{ border: 0 }}>
              <h3>
                <span>{t("side.agentThread")}</span>
              </h3>
              {agentThread ? (
                <button
                  type="button"
                  className="q-chk"
                  style={{ width: "100%", textAlign: "left" }}
                  onClick={() => openThread(agentThread.thread_id)}
                >
                  <AgentGlyph
                    glyph={glyphForThread(agentThread, hosts[agentThread.host]?.online ?? false)}
                    size={14}
                  />
                  <span className="grow">{agentThread.title}</span>
                  <span className="q-faint" style={{ fontSize: 12 }}>
                    {[
                      agentThread.workspace_path.split("/").filter(Boolean).pop(),
                      hosts[agentThread.host]?.name,
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                </button>
              ) : agentThreads.length > 0 ? null : (
                <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                  {t("side.noAgentThread")}
                </p>
              )}
              {agentThreads.length > (agentThread ? 1 : 0) ? (
                <ChipSelect
                  block
                  label={t("side.agentThread")}
                  placeholder={t("side.chooseThread")}
                  value={agentThread?.thread_id ?? ""}
                  options={threadOptions(agentThreads)}
                  onChange={setChosenThreadId}
                />
              ) : null}
              <div className="mt-2">
                <button
                  type="button"
                  className="q-btn ghost"
                  disabled={handBusy || !agentThread || handoffNeeds !== null}
                  onClick={() => void handToAgent(null)}
                >
                  <HandIcon className="q-icon s14" aria-hidden />
                  {handoff === "general" ? t("conversation.handing") : t("side.handPr")}
                </button>
                {handoffNeeds ? (
                  <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                    {handoffNeeds}
                  </p>
                ) : null}
              </div>
              {offered && offered.start.block !== "not_applicable" ? (
                <>
                  <div className="mt-1">
                    <button
                      type="button"
                      className="q-btn ghost"
                      disabled={startBlock !== null}
                      onClick={startOnPr}
                    >
                      <FolderGit2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      {t("start.button")}
                    </button>
                  </div>
                  <p className="q-pr-why">{startBlock ?? t("start.hint")}</p>
                </>
              ) : null}
            </div>
            {!account ? (
              <div className="q-side-sec" style={{ border: 0 }}>
                <p className="q-faint" style={{ fontSize: 12 }}>
                  {t("side.noAccount")}{" "}
                  <button type="button" className="q-link" onClick={onOpenSettings}>
                    {t("side.addOne")}
                  </button>
                </p>
              </div>
            ) : null}
          </aside>
        </div>
      </div>
    </main>
  );
}
