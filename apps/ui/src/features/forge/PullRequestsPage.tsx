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
import {
  memo,
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { PhoneBackButton, PhoneLargeTitle, PhoneNavButton } from "@/components/shell/PhoneNav";
import { Button, buttonVariants } from "@/components/ui/button";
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
import {
  LoadingAnnouncement,
  LoadingState,
  Skeleton,
  SkeletonText,
} from "@/components/ui/skeleton";
import { Tabs, TabsCount, TabsList, TabsTab } from "@/components/ui/tabs";
import { Tip } from "@/components/ui/tooltip";
import { PrActions } from "@/features/forge/actions/PrActions";
import { hasNoActions, PANEL_ACTIONS } from "@/features/forge/actions/plan";
import { PrArtifacts } from "@/features/forge/artifacts";
import { draftPlace, useCommentDrafts } from "@/features/forge/commentDrafts";
import { type DraftComment, useDraftReview } from "@/features/forge/discussion/draftReview";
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
  type PrList,
  type PrRefine,
  sameRefine,
} from "@/features/forge/list/listView";
import { PrListTools } from "@/features/forge/list/PrListTools";
import { CloseQuestion, PrRow } from "@/features/forge/list/PrRow";
import { usePrList } from "@/features/forge/list/usePrList";
import { useRowActions } from "@/features/forge/list/useRowActions";
import { useRowIntent } from "@/features/forge/list/useRowIntent";
import {
  actingName,
  BlockReasons,
  PrActionsPanel,
  ReviewButtons,
} from "@/features/forge/PrActions";
import {
  type DiffMemory,
  mayNotRead,
  type PrMemory,
  type PrTab,
  prMemory,
} from "@/features/forge/pageMemory";
import { type PrThread, usePrThreads } from "@/features/forge/prThreads";
import {
  beginPrWrite,
  endPrWrite,
  type PrOutcome,
  prPlace,
  usePrOutcomes,
  usePrWrites,
} from "@/features/forge/prWrites";
import { prKey, prRevision } from "@/features/forge/review/fingerprint";
import { GuideBar, GuidePanel } from "@/features/forge/review/GuidePanel";
import { PrFile } from "@/features/forge/review/PrFile";
import { useDiffJump } from "@/features/forge/review/useDiffJump";
import { ViewedProgress } from "@/features/forge/review/ViewedControls";
import { useViewedFiles } from "@/features/forge/review/viewedFiles";
import type { Access, AccessRead } from "@/features/forge/route/account";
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
import { useWorkspaceRemotes } from "@/features/forge/route/useWorkspaceRemotes";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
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
import { useTrackerReads } from "@/features/issues/useTrackerReads";
import { useProjects } from "@/features/projects/store";
import type {
  ForgeAccount,
  ForgeChecks,
  ForgeComment,
  ForgeCommentPage,
  ForgeCommits,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgePrAction,
  ForgePrActionKind,
  ForgePrActions,
  ForgePrSummary,
  ForgePrWrite,
  ForgePullRequest,
  ForgeRepoRef,
  ForgeReviewThread,
  PrLinkedThread,
  Project,
  ProtoErrorCode,
} from "@/gen";
import { dropEmptyFields, useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { glyphForThread } from "@/lib/agent";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { userSeed } from "@/lib/entities";
import { formatAge, formatList, formatNumber, formatRelativeTime } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { formDrafts } from "@/lib/sideDrafts";
import {
  getClient,
  getState,
  limitThreadReads,
  navigate,
  onClientChange,
  openNewThread,
  openThread,
  pushToast,
  useApp,
} from "@/lib/store/appStore";
import { frontThreadId, stableThreadId } from "@/lib/store/machines";
import { cn } from "@/lib/utils";

const FILTERS: PrList[] = ["open", "mine", "review"];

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
  threads: readonly PrThread[],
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
function threadOptions(threads: PrThread[]) {
  return threads.map((thread) => ({
    value: thread.thread_id,
    label: thread.title,
    ...(thread.branch ? { hint: thread.branch } : {}),
  }));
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

/**
 * One tab's own load failure, with the rest of the PR still on screen. It stays
 * until the next answer: a Retry makes its button busy, not the error go.
 */
function TabError({
  title,
  message,
  busy,
  onRetry,
}: {
  title: string;
  message: string;
  busy: boolean;
  onRetry: () => void;
}) {
  const { t } = useTranslation("common");
  return (
    <div className="q-empty" style={{ margin: "18px 0" }}>
      <h3>{title}</h3>
      <p>{message}</p>
      <ActButton className="q-btn secondary" busy={busy} onClick={onRetry}>
        {t("retry")}
      </ActButton>
    </div>
  );
}

/** Above rows that could not be read again. They stay. */
function NotReadAgain({
  message,
  busy,
  onRetry,
}: {
  message: string;
  busy: boolean;
  onRetry: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  return (
    <p className="q-pr-why" role="alert">
      {t("notReadAgain")} {message}{" "}
      <ActButton className="q-link" busy={busy} onClick={onRetry}>
        {t("common:retry")}
      </ActButton>
    </p>
  );
}

/** A tab's count. Until it is known it is blank, in the room it will take. */
function Count({ value, title }: { value: number | string | null; title?: string | undefined }) {
  return (
    <TabsCount className="q-pr-count" title={title}>
      {typeof value === "number" ? formatNumber(value) : value}
    </TabsCount>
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
  held,
  onRerun,
  showLog = true,
}: {
  checks: ForgeChecks;
  busy: boolean;
  /** The pull request was not read yet, so nothing is run on it. */
  held: boolean;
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
        <ActButton className="q-btn ghost" disabled={blocked || held} busy={busy} onClick={onRerun}>
          <SwapLabel on={busy ? 1 : 0} labels={[t("checks.rerunFailed"), t("checks.rerunning")]} />
        </ActButton>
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

/** The list before anything is known of it, in the frame it will have. */
function PrSkeleton() {
  const { t } = useTranslation("pullRequests");
  const isPhone = useIsPhone();
  return (
    <main className="q-main" aria-label={t("title")}>
      {isPhone ? <PhoneLargeTitle title={t("title")} /> : null}
      <header className="q-page-head q-pr-list-head">
        {isPhone ? null : <h1>{t("title")}</h1>}
        <Skeleton width={96} height={9} className="q-skel-wait" />
      </header>
      <div className="q-scroll">
        <LoadingState label={t("loading")}>
          <div className="q-pr-tools">
            <Skeleton shape="block" height={28} style={{ flex: 1 }} />
          </div>
          <div className="q-rows q-pr-rows">
            <PrRowsSkeleton rows={5} />
          </div>
        </LoadingState>
      </div>
    </main>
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
 * front, so another one starts afresh. So does another daemon that answers at
 * the same address, which has its own host id. A client that was replaced for
 * the same computer (a sign-in, a pairing) keeps the page, with what is typed on
 * it, but nothing the old one read.
 */
export function PullRequestsPage() {
  const front = useApp((state) => state.focus);
  const client = useSyncExternalStore(onClientChange, getClient, getClient);
  const host = useApp((state) => state.localHostId) ?? null;
  const [place, setPlace] = useState({ host, visit: 0 });
  if (host !== null && place.host !== host) {
    setPlace({ host, visit: place.host === null ? place.visit : place.visit + 1 });
  }
  return (
    <PullRequests
      key={`${front ?? ""}:${place.visit}`}
      client={client}
      memory={prMemory(client, { machine: front, host })}
    />
  );
}

/** Whether the page is still where the app is: only its layout goes away, not the visit. */
function onThisPage(): boolean {
  const { route } = getState().ui;
  return route.kind === "placeholder" && route.surface === "pulls";
}

type Opened = NonNullable<PrMemory["open"]>;

function PullRequests({ client, memory }: { client: ReinClient; memory: PrMemory }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const isPhone = useIsPhone();
  const threads = usePrThreads();
  const openThreadId = useApp((state) => frontThreadId(state.ui.selectedThreadId));
  // A cold deep link mounts this page before the socket handshake finishes.
  const connection = useApp((state) => state.connection.status);
  // Null until the account list arrived. Until then no request may leave the
  // choice of account to the daemon: another one could match by the time it
  // answers.
  const [access, setAccess] = useState<Access | null>(memory.access);
  const [loadingAccounts, setLoadingAccounts] = useState(true);
  const [accountsError, setAccountsError] = useState<string | null>(null);
  const [repo, setRepo] = useState<ForgeRepoRef | null>(() => repoFromQuery() ?? memory.repo);
  /** The repository on screen, for an answer about the one before. */
  const shownRepo = useLatest(repo);
  const [base, setBase] = useState(memory.base);
  const [filter, setFilter] = useState<PrList>(memory.list);
  const [opened, setOpened] = useState<Opened | null>(memory.open);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [refine, setRefine] = useState<PrRefine>(memory.refine ?? NO_REFINE);
  const { session, interrupted } = useTrackerReads(connection, access !== null, client);

  // Paths as one string: a thread that only did some work changes nothing here.
  const workspaceKey = useMemo(
    () =>
      JSON.stringify([...new Set(threads.map((thread) => thread.workspace_path).filter(Boolean))]),
    [threads],
  );
  const openWorkspace =
    threads.find((thread) => thread.thread_id === openThreadId)?.workspace_path ?? null;

  const frontAccess = useMemo<AccessRead>(
    () => access ?? (accountsError ? "failed" : undefined),
    [access, accountsError],
  );
  const route = usePrRoute(repo, frontAccess, reloadNonce);
  const { status: accountStatus, id: accountId } = route.account;
  const baseOf = JSON.stringify([route.machine, repo && repoKey(repo), accountId]);
  const defaultBranch = base?.of === baseOf ? base.branch : null;
  const canRead = (access?.accounts.length ?? 0) > 0 || route.elsewhere;

  const openSettings = useCallback(
    () => navigate({ kind: "placeholder", surface: "settings", path: "/settings/forges" }),
    [],
  );

  // Read once per daemon connection. A drop the transport resumes reads
  // nothing: `useTrackerReads` starts another session only for a new handshake,
  // or for a read the drop cut off.
  useEffect(() => {
    void reloadNonce;
    if (session === 0) return;
    let cancelled = false;
    setLoadingAccounts(true);
    frontApi()
      .accounts()
      .then((result) => {
        if (cancelled) return;
        setAccess(memory.keepAccess(result));
        setAccountsError(null);
        setLoadingAccounts(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        if (mayNotRead(cause)) {
          // This device may not read them any more, so neither what they read.
          memory.forgetRead();
          memory.access = null;
          setAccess(null);
        } else if (interrupted()) {
          return;
        }
        setAccountsError(errorMessage(cause));
        setLoadingAccounts(false);
      });
    return () => {
      cancelled = true;
    };
  }, [reloadNonce, session, interrupted, memory]);

  // Each workspace's remotes say which threads work in the chosen repository,
  // and choose the first one unless the URL or the last visit named it.
  const { remotes: workspaceRepos, settled } = useWorkspaceRemotes({
    ready: canRead && session > 0,
    workspaces: workspaceKey,
    open: openWorkspace,
    round: `${session}:${reloadNonce}`,
    known: memory.remotes,
    interrupted,
    onFirst: (first) => setRepo((current) => current ?? first),
  });
  // Two workspaces in the same checkout report the same remote; React and the
  // repository picker want one entry per remote and repository.
  const repos = useMemo(
    () => [
      ...new Map(
        [...workspaceRepos.values()]
          .flat()
          .map((item) => [`${item.remote}:${repoKey(item.repo)}`, item] as const),
      ).values(),
    ],
    [workspaceRepos],
  );
  // Only a thread that works in this repository may push to it or get its
  // pull requests. The open thread comes first, then the latest active.
  const repoThreads = useMemo(() => {
    if (!repo) return [];
    const rank = (thread: PrThread) => (thread.thread_id === openThreadId ? 0 : 1);
    return threads
      .filter(
        (thread) =>
          !thread.parent_thread_id &&
          workspaceRepos.get(thread.workspace_path)?.some((remote) => sameRepo(remote.repo, repo)),
      )
      .sort((a, b) => rank(a) - rank(b) || b.last_activity.localeCompare(a.last_activity));
  }, [threads, workspaceRepos, repo, openThreadId]);
  const branchThreads = useMemo(
    () => repoThreads.filter((thread) => thread.branch && thread.branch !== defaultBranch),
    [repoThreads, defaultBranch],
  );
  const threadBranch = branchThreads[0]?.branch ?? null;
  const filters = useMemo(
    () => (threadBranch ? [...FILTERS, "branch" as const] : FILTERS),
    [threadBranch],
  );

  // The branch pull requests open into, and the one no request starts from.
  const hasAccount = accountStatus === "ready" && route.account.account !== undefined;
  useEffect(() => {
    if (!repo || !hasAccount || session === 0) return;
    let cancelled = false;
    route
      .api()
      .repoInfo(repo, accountId)
      .then((info) => {
        if (!cancelled) setBase({ of: baseOf, branch: info.default_branch });
      })
      .catch(() => {
        // The person names the base branch themselves.
      });
    return () => {
      cancelled = true;
    };
  }, [repo, route.api, accountId, hasAccount, session, baseOf]);

  // Shown over the list, unless there is no account to read it with.
  const onDetail =
    opened !== null && repo !== null && (accountStatus === "reading" || accountStatus === "ready");
  const store = route.client ? prMemory(route.client) : null;
  const list = usePrList({
    memory: store,
    route,
    repo,
    list: filter,
    branch: filter === "branch" ? threadBranch : null,
    active: !onDetail,
    session,
    round: reloadNonce,
    interrupted,
  });
  const listLoading = list.pending !== null;

  // What the next visit starts from. The pull request on screen is kept only
  // for a layout that mounts the page again, such as a phone turned sideways.
  useEffect(() => {
    memory.remotes = workspaceRepos;
    memory.repo = repo;
    memory.base = base;
    memory.list = filter;
    memory.refine = refine;
    memory.open = opened;
  }, [memory, workspaceRepos, repo, base, filter, refine, opened]);
  useEffect(
    () => () => {
      if (!onThisPage()) memory.open = null;
    },
    [memory],
  );

  const reload = () => setReloadNonce((value) => value + 1);
  useRouteReturn(route.online, () => {
    if (list.error) reload();
  });

  const scroller = useRef<HTMLDivElement>(null);
  const place = useRef(memory.place);
  /** The row a pull request was opened from. */
  const pressed = useRef<number | null>(null);
  // A hidden list may lose its place, and a new one has none. Both have their
  // rows by now, so this is before anything is painted.
  const listKey = useLatest(list.key);
  useLayoutEffect(() => {
    if (onDetail) return;
    const box = scroller.current;
    if (box && place.current?.list === listKey.current) box.scrollTop = place.current.top;
    if (pressed.current === null) return;
    const row = box?.querySelector<HTMLElement>(`[data-pr-number="${pressed.current}"] > .q-row`);
    pressed.current = null;
    if (document.activeElement === null || document.activeElement === document.body) {
      row?.focus({ preventScroll: true });
    }
  }, [onDetail]);

  /** The pull request as its own page showed it last, for its row. */
  const seen = useRef<ForgePrSummary | null>(null);
  const openPr = useCallback((number: number, summary: ForgePrSummary | null = null) => {
    pressed.current ??= number;
    setOpened({ number, summary, tab: "conversation" });
  }, []);
  // The list is still there, with every page and its place. It is read again
  // in place, and until then the row says what was just seen.
  const closeDetail = () => {
    const now = seen.current;
    seen.current = null;
    if (now) {
      list.change((prs) =>
        prs.map((pr) =>
          prKey(pr.repo, pr.number) === prKey(now.repo, now.number)
            ? // Not its checks and review: the page's own read may not say them.
              { ...pr, title: now.title, state: now.state, draft: now.draft }
            : pr,
        ),
      );
    }
    setOpened(null);
  };
  useBackLayer(onDetail, closeDetail);
  const onTab = useCallback((tab: PrTab) => {
    setOpened((current) => (current && current.tab !== tab ? { ...current, tab } : current));
  }, []);

  // Rows from an earlier visit have no actions until the list was read again.
  const canAct = route.access.capabilities.some(
    (entry) => entry.forge === repo?.forge && entry.capabilities.pull_request_actions,
  );
  const visiblePrs = useMemo(
    () => list.rows.filter((pr) => matchesRefine(pr, refine)),
    [list.rows, refine],
  );
  const front = useApp((state) => state.focus);
  const placeOf = (pr: ForgePrSummary) =>
    prPlace(route.machine ?? front, accountId, pr.repo, pr.number);
  const rowActions = useRowActions({
    rows: visiblePrs,
    accountId: canAct && list.fresh ? accountId : null,
    openApi: route.api,
    onChanged: (changed, state) => {
      store?.forgetDetail(placeOf(changed));
      list.change((prs) =>
        prs.map((pr) =>
          prKey(pr.repo, pr.number) === prKey(changed.repo, changed.number)
            ? { ...pr, state, draft: state === "draft" }
            : pr,
        ),
      );
    },
  });
  // The press that opens a row is seen coming: its pull request is read from
  // then on, unless the link has no room for a guess.
  const intent = useRowIntent<ForgePrSummary>(
    (pr) => {
      const connected = route.client?.getSnapshot();
      if (accountStatus !== "ready" || !store || !connected) return;
      if (connected.status !== "online" || limitThreadReads(connected)) return;
      store.ahead.start(placeOf(pr), () => route.api().getPr(pr.repo, pr.number, accountId));
    },
    () => store?.ahead.leave(),
  );

  // Read again after a dropped connection, the accounts already here stay, and
  // with them the page and what is being written on it.
  if (accountsError && !access && !route.away) {
    return (
      <main className="q-main" aria-label={t("title")}>
        <div className="q-page">
          <div className="q-center-empty">
            <div className="q-empty w-105">
              <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
              <h3>{t("accountsFailed")}</h3>
              <p>{accountsError}</p>
              <ActButton className="q-btn secondary" busy={loadingAccounts} onClick={reload}>
                {t("common:retry")}
              </ActButton>
            </div>
          </div>
        </div>
      </main>
    );
  }
  if (loadingAccounts && !access) return <PrSkeleton />;
  if (!canRead && route.reading) return <PrSkeleton />;
  if (!canRead) return <EmptyForge onSettings={openSettings} />;

  if (!repo) {
    if (!settled) return <PrSkeleton />;
    return (
      <main className="q-main" aria-label={t("title")}>
        <header className="q-page-head">
          <h1>{t("title")}</h1>
        </header>
        <NoRepo onSettings={openSettings} />
      </main>
    );
  }

  const notRead = list.error && !list.error.more && list.rows.length > 0;
  return (
    <>
      <main className="q-main" aria-label={t("title")} hidden={onDetail}>
        {isPhone ? (
          <PhoneLargeTitle
            title={t("title")}
            actions={
              <PhoneNavButton label={t("refresh")} onClick={reload}>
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
                // The same repository reads nothing again, so its rows stay.
                if (!next || sameRepo(next.repo, repo)) return;
                setRepo(next.repo);
                // The next repository's threads are on other branches.
                setFilter((current) => (current === "branch" ? "open" : current));
              }}
            />
          ) : null}
          <RoutePicker route={route} repo={repo} />
          <AccountPicker route={route} repo={repo} />
          <span className="grow" />
          <SegmentedControl
            className="max-[760px]:order-last max-[760px]:basis-full max-[760px]:overflow-x-auto max-[760px]:[scrollbar-width:none] max-[760px]:[&>[data-slot=segmented-control-item]]:flex-1"
            aria-label={t("filters.label")}
            value={filter}
            onValueChange={(value) => {
              if (value) setFilter(value as PrList);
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
            accounts={accountsForRepo(access?.accounts ?? [], repo)}
            onOpened={(pr, shown) => {
              // The list may be another repository's by now, and the person may
              // be reading something else.
              if (!shownRepo.current || !sameRepo(shownRepo.current, repo)) return;
              list.change((prs) => [pr.summary, ...prs]);
              if (shown) openPr(pr.summary.number, pr.summary);
            }}
          />
          {isPhone ? null : (
            <Tip label={t("refresh")}>
              <button
                type="button"
                className="q-ibtn"
                aria-label={t("refresh")}
                aria-busy={listLoading || undefined}
                onClick={reload}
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
        <div
          ref={scroller}
          className="q-scroll"
          onScroll={(event) => {
            if (event.currentTarget.clientHeight === 0) return;
            place.current = { list: list.key, top: event.currentTarget.scrollTop };
            memory.place = place.current;
          }}
        >
          <PrListTools
            list={filter}
            lists={filters}
            refine={refine}
            onRefine={setRefine}
            onApply={(view) => {
              const { name: _name, list: wanted, ...next } = view;
              setRefine(next);
              setFilter(wanted);
            }}
          />
          {accountStatus === "choose" ? (
            <AccountQuestion route={route} repo={repo} />
          ) : list.error && route.offers.length > 0 ? (
            <RouteOffer route={route} repo={repo} />
          ) : list.error && list.rows.length === 0 ? (
            // It stays, with its button busy, until the next answer.
            <div className="q-center-empty">
              <div className="q-empty w-105">
                <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
                <h3>{t("listFailed")}</h3>
                <p>{list.error.message}</p>
                <ActButton className="q-btn secondary" busy={listLoading} onClick={reload}>
                  {t("common:retry")}
                </ActButton>
              </div>
            </div>
          ) : listLoading && list.rows.length === 0 ? (
            <LoadingState className="q-rows q-pr-rows" label={t("loading")}>
              <PrRowsSkeleton rows={5} />
            </LoadingState>
          ) : list.rows.length === 0 ? (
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
                    waiting={canAct && !list.fresh}
                  >
                    <button
                      type="button"
                      className="q-row"
                      {...intent(pr)}
                      onClick={() => openPr(pr.number, pr)}
                    >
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
                  change replaces the rows in place, so it adds no placeholder rows. */}
              {list.pending === "more" ? (
                <LoadingState label={t("common:loading")}>
                  <PrRowsSkeleton rows={2} />
                </LoadingState>
              ) : null}
              {list.hasMore ? (
                <div className="py-3 px-2">
                  {sameRefine(refine, NO_REFINE) ? null : (
                    <p className="q-faint mb-2 text-xs">{t("refine.loadedOnly")}</p>
                  )}
                  <ActButton
                    className="q-btn secondary"
                    disabled={listLoading || !list.fresh}
                    onClick={() => void list.loadMore()}
                  >
                    {t("loadMore")}
                  </ActButton>
                  {list.error?.more ? (
                    <p className="q-pr-why" role="alert">
                      {list.error.message}
                    </p>
                  ) : null}
                </div>
              ) : null}
            </div>
          )}
        </div>
        {/* Over the list, so the rows keep their place. */}
        {notRead ? (
          <p className="q-pr-float" role="alert">
            {t("notReadAgain")} {list.error?.message}{" "}
            <ActButton className="q-link" busy={listLoading} onClick={reload}>
              {t("common:retry")}
            </ActButton>
          </p>
        ) : list.pending === "list" && list.rows.length > 0 && !list.fresh ? (
          <RefreshingNote />
        ) : null}
        <CloseQuestion actions={rowActions} />
      </main>
      {/* Without an account to use, the list asks for one first. Another account
          starts the detail afresh (its key), so nothing it did not read or write
          itself stays on the page. */}
      {onDetail && opened ? (
        <PrApiProvider value={route.api}>
          <PrDetail
            key={`${route.machine ?? ""}:${accountStatus === "ready" ? (accountId ?? "") : "?"}:${repoKey(repo)}#${opened.number}`}
            repo={repo}
            number={opened.number}
            seed={opened.summary ?? list.rows.find((pr) => pr.number === opened.number) ?? null}
            tab={opened.tab}
            ready={accountStatus === "ready" && session > 0}
            memory={store}
            seen={seen}
            route={route}
            threads={threads}
            repoThreads={repoThreads}
            defaultBranch={defaultBranch}
            onTab={onTab}
            onBack={closeDetail}
            onOpenSettings={openSettings}
            onOpenPr={openPr}
          />
        </PrApiProvider>
      ) : null}
    </>
  );
}

/** Says that what is shown is from an earlier visit, once reading it again takes a moment. */
function RefreshingNote() {
  const { t } = useTranslation("common");
  return (
    <p className="q-pr-float q-pr-refreshing" role="status">
      {t("refreshing")}
    </p>
  );
}

/** What a pull request is opened from: a thread, the branch it was on then, and its title. */
type PrHead = { host: string; threadId: string; branch: string; title: string };

/** `thread` as it is now, or null without a branch. */
function headOf(thread: PrThread): PrHead | null {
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
  threads: PrThread[];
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
          <ActButton
            className={buttonVariants()}
            busy={busy}
            disabled={blocked !== null || title.trim() === "" || base.trim() === ""}
            onClick={() => void submit()}
          >
            <SwapLabel on={busy ? 1 : 0} labels={[t("open.submit"), t("open.submitting")]} />
          </ActButton>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Stable ref callback: focuses the reply box the moment the user opens it. */
const focusOnMount = (element: HTMLElement | null) => element?.focus();

/** The diff lines a review thread is anchored to, quoted above its comments. */
const ThreadQuote = memo(function ThreadQuote({
  file,
  line,
}: {
  file: ForgeFileDiff | undefined;
  line: number | null;
}) {
  const quoted = useMemo(() => {
    if (!file || line === null) return [];
    const rows = parsePatch(file.patch).filter((row) => row.kind !== "hunk");
    const at = rows.findIndex((row) => (row.newLine ?? row.oldLine) === line);
    return at < 0 ? [] : rows.slice(Math.max(0, at - 1), at + 1);
  }, [file, line]);
  if (quoted.length === 0) return null;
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
});

/** A thread in the side column. It alone follows what that thread does. */
function ThreadLine({
  threadId,
  title,
  place = false,
  children,
}: {
  threadId: string;
  title: string;
  /** Also says the folder and the computer it works in. */
  place?: boolean;
  children?: ReactNode;
}) {
  const thread = useApp((state) => state.threads[threadId]);
  const host = useApp((state) => (thread ? state.hosts[thread.host] : undefined));
  return (
    <button
      type="button"
      className="q-chk"
      style={{ width: "100%", textAlign: "start" }}
      onClick={() => openThread(threadId)}
    >
      {thread ? (
        <AgentGlyph glyph={glyphForThread(thread, host?.online ?? false)} size={14} />
      ) : null}
      <span className="grow">{title}</span>
      {place && thread ? (
        <span className="q-faint" style={{ fontSize: 12 }}>
          {[thread.workspace_path.split("/").filter(Boolean).pop(), host?.name]
            .filter(Boolean)
            .join(" · ")}
        </span>
      ) : null}
      {children}
    </button>
  );
}

/** Comments still on their way are not the forge's: another visit reads them. */
function posted(page: ForgeCommentPage | null): ForgeCommentPage | null {
  if (!page) return null;
  const real = (comment: { comment_id: string }) => !comment.comment_id.startsWith("tmp_");
  return {
    ...page,
    comments: page.comments.filter(real),
    threads: page.threads.map((thread) => ({ ...thread, comments: thread.comments.filter(real) })),
  };
}

/** `next`, with the files that are as they were kept, so they are not drawn again. */
function sameFiles(before: ForgeFileDiff[], next: ForgeFileDiff[]): ForgeFileDiff[] {
  const known = new Map(before.map((file) => [file.path, file]));
  return next.map((file) => {
    const old = known.get(file.path);
    return old && JSON.stringify(old) === JSON.stringify(file) ? old : file;
  });
}

const NO_FILES: ForgeFileDiff[] = [];
const NO_COMMENTS: DraftComment[] = [];
const NO_LABELS: ForgePullRequest["labels"] = [];
const NO_REVIEWS: ForgePullRequest["reviewers"] = [];

/**
 * One pull request. It opens in its final frame with what is known: the row it
 * was opened from, or what this page showed on an earlier visit. Nothing can be
 * done with either (ADR-298): actions come with the first read of this visit.
 */
function PrDetail({
  repo,
  number,
  seed,
  tab,
  ready,
  memory,
  seen,
  route,
  threads,
  repoThreads,
  defaultBranch,
  onTab,
  onBack,
  onOpenSettings,
  onOpenPr,
}: {
  repo: ForgeRepoRef;
  number: number;
  /** The row it was opened from. */
  seed: ForgePrSummary | null;
  tab: PrTab;
  /** The account to read it with is known, and there was a connection. */
  ready: boolean;
  /** What was read through the route's computer. */
  memory: PrMemory | null;
  /** Gets the pull request as it is shown, for the list's row. */
  seen: RefObject<ForgePrSummary | null>;
  route: PrRoute;
  threads: PrThread[];
  /** The threads that work in `repo`. */
  repoThreads: PrThread[];
  defaultBranch: string | null;
  onTab: (tab: PrTab) => void;
  onBack: () => void;
  onOpenSettings: () => void;
  onOpenPr: (number: number) => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const isPhone = useIsPhone();
  const machine = useApp((state) => state.focus);
  // The page is mounted for one account, so this holds for its whole life.
  const { account, id: accountId, candidates } = route.account;
  // What is on its way outlives the page, by computer, account and number.
  const place = prPlace(route.machine ?? machine, accountId, repo, number);
  const [kept] = useState(() => memory?.detail(place) ?? null);
  const store = useLatest(memory);
  const [pr, setPr] = useState<ForgePullRequest | null>(kept?.pr ?? null);
  /** It was read since the page opened. What it shows before that offers nothing. */
  const [fresh, setFresh] = useState(false);
  /** The first read was refused: what was known before is not shown either. */
  const [refused, setRefused] = useState(false);
  const [comments, setComments] = useState<ForgeCommentPage | null>(kept?.comments ?? null);
  const [checks, setChecks] = useState<ForgeChecks | null>(kept?.checks ?? null);
  const [commits, setCommits] = useState<ForgeCommits | null>(kept?.commits ?? null);
  const [diff, setDiff] = useState<(DiffMemory & { round: number }) | null>(
    kept?.diff ? { ...kept.diff, round: 0 } : null,
  );
  const diffFiles = diff?.files ?? NO_FILES;
  const diffPage = diff?.page ?? null;
  const [diffLoading, setDiffLoading] = useState(false);
  const [loading, setLoading] = useState(true);
  /** Why the last read of the pull request failed; what is shown is from before. */
  const [error, setError] = useState<string | null>(null);
  /** It may be merged or closed by now: nobody has read it since. */
  const [inDoubt, setInDoubt] = useState(false);
  const [commentsLoading, setCommentsLoading] = useState(true);
  const [commentsError, setCommentsError] = useState<string | null>(null);
  const [diffReading, setDiffReading] = useState(true);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [commitsLoading, setCommitsLoading] = useState(true);
  const [commitsError, setCommitsError] = useState<string | null>(null);
  const [checksLoading, setChecksLoading] = useState(true);
  const [checksError, setChecksError] = useState<string | null>(null);
  // Bumped by every live checks update. A request that started before the
  // update carries an older generation, so its late answer (or failure) must
  // not overwrite the fresher snapshot the daemon pushed.
  const checksGeneration = useRef(0);
  // One nonce per request. A tab's Retry bumps only its own, so the PR header
  // and the checks stay on screen while that tab loads again.
  const [detailNonce, setDetailNonce] = useState(0);
  const [commentsNonce, setCommentsNonce] = useState(0);
  const [checksNonce, setChecksNonce] = useState(0);
  const [commitsNonce, setCommitsNonce] = useState(0);
  const [diffNonce, setDiffNonce] = useState(0);
  // Each time the page asks for the commits the pull request has now. Changed
  // files of an earlier round stay on screen until the new ones are there, but
  // nothing may be decided over them meanwhile (ADR-266).
  const [round, setRound] = useState(1);
  const askedRound = useLatest(round);
  /** The round the pull request, and what can be done with it, were read in. */
  const [prRound, setPrRound] = useState(0);
  const [actionsRound, setActionsRound] = useState(0);
  const [replyOpen, setReplyOpen] = useState<Record<string, boolean>>({});
  /** This pull request is on screen: a late answer opens nothing over another page. */
  const onScreen = useRef(false);
  const page = useRef<HTMLElement>(null);
  useEffect(() => {
    onScreen.current = true;
    // The row that was pressed is hidden now, and the focus went with it.
    if (document.activeElement === null || document.activeElement === document.body) {
      page.current?.focus({ preventScroll: true });
    }
    return () => {
      onScreen.current = false;
    };
  }, []);
  const [linkedThreads, setLinkedThreads] = useState<PrLinkedThread[] | null>(null);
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
  const writes = usePrWrites(place);
  const acting = writes.get("act") ?? null;
  const commentBusy = writes.has("comment");
  const rerunBusy = writes.has("rerun");
  const handoff = writes.get("hand") ?? null;
  const handBusy = handoff !== null;
  const commentDraft = drafts.read();
  const caps = capabilities.find((entry) => entry.forge === repo.forge)?.capabilities ?? null;
  /** The newest that is known: the row can be ahead of an earlier visit, or behind it. */
  const summary: ForgePrSummary | null = fresh
    ? (pr?.summary ?? null)
    : refused
      ? null
      : pr && !(seed && seed.updated_at > pr.summary.updated_at)
        ? pr.summary
        : seed;
  const headBranch = summary?.head_branch;
  // The threads that may get this PR: the ones linked to it, wherever they
  // work, then the ones in its repository.
  const agentThreads = useMemo(() => {
    const linked = (linkedThreads ?? [])
      .map((link) => threads.find((thread) => thread.thread_id === link.thread_id))
      .filter((thread) => thread !== undefined);
    return [...new Set([...linked, ...repoThreads])];
  }, [linkedThreads, threads, repoThreads]);
  // The person's choice, else a linked thread, else one on the PR's own
  // branch. Any other thread works on something else: it is only offered.
  const agentThread = useMemo(() => {
    const byId = (id: string | undefined) => agentThreads.find((thread) => thread.thread_id === id);
    const branch = headBranch;
    return (
      byId(chosenThreadId ?? undefined) ??
      agentThreads.find((thread) =>
        linkedThreads?.some((link) => link.thread_id === thread.thread_id),
      ) ??
      (branch && branch !== defaultBranch
        ? repoThreads.find((thread) => thread.branch === branch)
        : undefined) ??
      null
    );
  }, [agentThreads, chosenThreadId, linkedThreads, repoThreads, defaultBranch, headBranch]);

  const shownPr = useLatest(fresh ? pr : null);
  useEffect(() => {
    if (!ready) return;
    let cancelled = false;
    detailRead.current += 1;
    const read = detailRead.current;
    const current = () => !cancelled && read === detailRead.current;
    const asked = askedRound.current;
    setLoading(true);
    // What a read replaces stays on screen until it answers, an error too. Every
    // tab owns its own request, so one failed request (a diff, a comment page)
    // cannot hide the PR header and the checks. The press that opened the page
    // may have started the first one already.
    const ahead = detailNonce === 0 ? store.current?.ahead.take(place) : null;
    (ahead ?? api().getPr(repo, number, accountId))
      .then((detail) => {
        if (!current()) return;
        const shown = takeHead.current ? undefined : shownPr.current?.summary.head_sha;
        // The same commit as before: the files on screen are its files.
        const before = kept?.pr.summary.head_sha ?? null;
        if (before !== null && before === detail.summary.head_sha) {
          setDiff((files) => (files?.round === 0 ? { ...files, round: 1 } : files));
        }
        takeHead.current = false;
        setPr(shown === undefined ? detail : atHead(detail, shown));
        if (shown === undefined) setPrRound(asked);
        setFresh(true);
        setRefused(false);
        setError(null);
        setInDoubt(false);
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (!current()) return;
        if (mayNotRead(cause) && !shownPr.current) {
          store.current?.forgetDetail(place);
          setRefused(true);
          setPr(null);
          setComments(null);
          setChecks(null);
          setCommits(null);
          setDiff(null);
        }
        setError(errorMessage(cause));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, detailNonce, ready, place, kept]);

  // Linked threads are their own read: a forge failure there must not hide the
  // PR header, and the reverse lookup can lag without the page looking broken.
  useEffect(() => {
    void detailNonce;
    if (!ready) return;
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
  }, [repo, number, detailNonce, ready]);

  useEffect(() => {
    void commentsNonce;
    if (!ready) return;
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
  }, [api, repo, number, accountId, commentsNonce, ready]);

  useEffect(() => {
    void checksNonce;
    if (!ready) return;
    let cancelled = false;
    const generation = checksGeneration.current;
    setChecksLoading(true);
    api()
      .checks(repo, number, accountId)
      .then((result) => {
        if (cancelled || generation !== checksGeneration.current) return;
        setChecks(result);
        setChecksError(null);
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
  }, [api, repo, number, accountId, checksNonce, ready]);

  /** Counts the reads of the changed files, so a page asked for before a refresh is dropped. */
  const diffRead = useRef(0);
  const shownDiff = useLatest(diff);
  useEffect(() => {
    void diffNonce;
    if (!ready) return;
    diffRead.current += 1;
    const read = diffRead.current;
    const current = () => read === diffRead.current;
    const asked = askedRound.current;
    // As many pages as are on screen, so a refresh leaves nobody at the top.
    const depth = shownDiff.current?.page.page ?? 1;
    setDiffReading(true);
    setDiffLoading(false);
    void (async () => {
      try {
        let files: ForgeFileDiff[] = [];
        let last: ForgeDiffPage | null = null;
        do {
          const next: ForgeDiffPage = await api().getDiff(
            repo,
            number,
            (last?.page ?? 0) + 1,
            null,
            accountId,
          );
          if (!current()) return;
          files = last ? mergeDiffPages(files, next) : next.files;
          last = next;
        } while (last.has_more && last.page < depth);
        const shown = { page: last, files, round: asked };
        setDiff((before) => ({ ...shown, files: sameFiles(before?.files ?? NO_FILES, files) }));
        setDiffError(null);
      } catch (cause) {
        if (!current()) return;
        // Files of a commit the page has moved on from say nothing about this one.
        setDiff((before) => (before && before.round < askedRound.current ? null : before));
        setDiffError(errorMessage(cause));
      }
      setDiffReading(false);
    })();
    return () => {
      if (current()) diffRead.current += 1;
    };
  }, [api, repo, number, accountId, diffNonce, ready]);

  useEffect(() => {
    void commitsNonce;
    if (!ready) return;
    let cancelled = false;
    setCommitsLoading(true);
    api()
      .commits(repo, number, accountId)
      .then((commitList) => {
        if (cancelled) return;
        setCommits(commitList);
        setCommitsError(null);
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
  }, [api, repo, number, accountId, commitsNonce, ready]);

  // What the account can do depends on the head, the checks and the rules, so
  // it is read again after anything that may change it.
  useEffect(() => {
    void actionsNonce;
    void detailNonce;
    if (!canAct || !ready) return;
    let cancelled = false;
    const asked = askedRound.current;
    let retry: ReturnType<typeof setTimeout> | undefined;
    api()
      .prActions(repo, number, accountId)
      .then((result) => {
        if (cancelled) return;
        setActions(result);
        setActionsRound(asked);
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
  }, [api, repo, number, accountId, canAct, actionsNonce, detailNonce, ready]);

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

  // Another client for the same computer (a sign-in, a pairing) says so with
  // its first handshake, not with a reconnect: everything is read again, at the
  // commit there is now, and nothing the old one read is acted on.
  const readBy = useRef(route.client);
  const readAll = useLatest(() => retryPage());
  useEffect(() => {
    if (!route.client || readBy.current === route.client) return;
    const replaced = readBy.current !== null;
    readBy.current = route.client;
    if (!replaced) return;
    setFresh(false);
    readAll.current();
  }, [route.client]);

  // What another visit starts with. A state nobody could confirm is not kept.
  useEffect(() => {
    if (!fresh || !pr) return;
    seen.current = pr.summary;
    if (inDoubt) memory?.forgetDetail(place);
    else {
      memory?.keepDetail(place, {
        pr,
        comments: posted(comments),
        checks,
        commits,
        diff: diff && diff.round >= round ? { page: diff.page, files: diff.files } : null,
      });
    }
  }, [fresh, pr, inDoubt, comments, checks, commits, diff, round, memory, place, seen]);
  /** Ends an action. What was read before it says nothing about the pull request now. */
  const endAct = (outcome: PrOutcome) => {
    store.current?.forgetDetail(place);
    endPrWrite(place, "act", outcome);
  };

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
    setRound((value) => value + 1);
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
      setRound((value) => value + 1);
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
  const discussionAccount = fresh && caps?.pull_request_review ? accountId : null;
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
    const seenHead = offered && !settling ? pr?.summary.head_sha : null;
    if (!seenHead || !beginPrWrite(place, "act", actingName(action))) return;
    const words = action.type === "review" ? action.body : "";
    const settle = words === "" ? undefined : drafts.send(words);
    // Only these can leave the pull request merged, closed or open.
    const changesState = action.type !== "review" && action.type !== "resolve_thread";
    let outcome: PrOutcome = {};
    try {
      const { pr: after, notice } = await api().actOnPr(repo, number, seenHead, action, accountId);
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
      endAct(outcome);
    }
  };

  const startOnPr = () => {
    const seenHead = offered && !settling ? pr?.summary.head_sha : null;
    if (!pr || !seenHead || !startIn) return;
    openNewThread({
      ...startIn,
      carry: {
        text: t("start.prompt"),
        pull: {
          repo,
          number,
          headSha: seenHead,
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
    if (!diffPage?.has_more || diffLoading || diffReading) return;
    const read = diffRead.current;
    setDiffLoading(true);
    try {
      const next = await api().getDiff(repo, number, diffPage.page + 1, null, accountId);
      if (read !== diffRead.current) return;
      setDiff((before) =>
        before ? { ...before, page: next, files: mergeDiffPages(before.files, next) } : before,
      );
    } catch (cause) {
      if (read !== diffRead.current) return;
      pushToast({
        title: t("toast.diffMoreFailed"),
        description: errorMessage(cause),
        variant: "error",
      });
    }
    setDiffLoading(false);
  };

  const labels = pr?.labels ?? NO_LABELS;
  /** The commit a review started here is of. */
  const reviewHead = fresh ? (pr?.summary.head_sha ?? null) : null;
  const draftsByPath = useMemo(() => {
    const byPath = new Map<string, DraftComment[]>();
    for (const comment of draftReview.review.comments) {
      byPath.set(comment.path, [...(byPath.get(comment.path) ?? []), comment]);
    }
    return byPath;
  }, [draftReview.review.comments]);
  const revision = pr ? prRevision(pr.summary) : "";
  const viewed = useViewedFiles(prKey(repo, number), revision);
  const jumpToFile = useDiffJump({
    active: tab === "files" && (diffError === null || diff !== null),
    page: diffPage?.page ?? 0,
    hasMore: diffPage?.has_more ?? false,
    loading: diffReading || diffLoading,
    loadMore: loadMoreDiff,
  });
  const openFile = (path: string) => {
    viewed.setOpen(path, true);
    onTab("files");
    jumpToFile(path);
  };

  const submitReply = async (thread: ForgeReviewThread) => {
    const id = thread.thread_id;
    const body = drafts.read(id).trim();
    if (!body || !beginPrWrite(place, `reply:${id}`)) return;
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
    const body = commentDraft.trim();
    if (!body || !comments || acting !== null || !beginPrWrite(place, "comment")) return;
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

  const state = inDoubt
    ? ({ label: t("detail.stateUnknown"), tone: "" } as const)
    : summary && stateLabel(summary.state);
  // What an earlier visit read of these is not what holds now.
  const mergeable = inDoubt || !fresh || !pr ? null : mergeableLabel(pr.mergeable);
  const talk = comments
    ? comments.comments.length + comments.threads.filter((thread) => !thread.resolved).length
    : null;
  // The files on screen are of the commit before, until the new ones are there.
  const oldFiles = diff !== null && diff.round < round;
  /** The page is on its way to other commits, so nothing on it can be decided on. */
  const settling = prRound < round || oldFiles || (actions !== null && actionsRound < round);
  const moved = fresh && !settling && actions !== null && actions.head_sha !== pr?.summary.head_sha;
  // Nothing is offered for commits the page does not show, or did not read itself.
  const offered = panel && fresh && !moved && !inDoubt ? actions : null;
  const reasonWords = { forge: forgeLabel(repo.forge), base: summary?.base_branch ?? "" };
  const resolveBlock = offered ? blockReason(offered.resolve_threads.block, reasonWords) : null;
  const startBlock = offered
    ? (blockReason(offered.start.block, reasonWords) ??
      handoffNeeds ??
      (startIn ? null : t("start.needsProject")))
    : null;
  /** Nothing but its row is known, and the read failed. */
  const failed = !pr && error !== null;
  /** The discussion's own tools know this conversation, and say so per thread. */
  const resolvesItself = ({ thread_id: id }: ForgeReviewThread) =>
    discussion.tools !== null &&
    (discussion.tools.resolvable_threads.includes(id) ||
      discussion.tools.reopenable_threads.includes(id));

  const opened = !pr
    ? null
    : isNow(pr.created_at)
      ? t("detail.openedByNow", { author: pr.summary.author })
      : t("detail.openedBy", {
          author: pr.summary.author,
          when: formatRelativeTime(pr.created_at),
        });
  const onForge = t("detail.onForge", {
    repo: `${repo.owner}/${repo.repo}`,
    forge: forgeLabel(repo.forge),
  });
  /** A word of the header that only the pull request itself says. */
  const unknown = (width: number) => (
    <span className="q-pr-blank q-skel-wait">
      <Skeleton width={width} height={9} />
    </span>
  );

  return (
    <main ref={page} className="q-main q-pr-page" tabIndex={-1} aria-label={t("detail.label")}>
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
          {summary ? (
            <SubjectTitle
              discussion={discussion}
              title={summary.title}
              number={number}
              style={isPhone ? undefined : { fontSize: 16, lineHeight: "22px" }}
            />
          ) : (
            <h1 style={isPhone ? undefined : { fontSize: 16, lineHeight: "22px" }}>
              {failed ? null : unknown(280)} <span className="q-faint font-normal">#{number}</span>
            </h1>
          )}
          {!summary && failed ? null : isPhone ? (
            // On a phone the line flows as text. Each "·" is held to the item
            // before it by a no-break space, so a wrapped line never starts
            // with a separator.
            <p className="q-muted q-pr-meta-flow">
              {summary && state ? (
                <>
                  <span className={`q-badge ${state.tone}`}>{state.label}</span>{" "}
                  <span className="mono">{summary.head_branch}</span>
                  {"\u00a0→ "}
                  <span className="mono">{summary.base_branch}</span>
                </>
              ) : (
                unknown(180)
              )}
              {[
                ["commits", pr ? t("detail.commits", { count: pr.commits }) : unknown(56)],
                ["opened", opened ?? unknown(150)],
                ["forge", onForge],
              ].map(([key, item]) => (
                <span key={key as string}>
                  {"\u00a0· "}
                  {item}
                </span>
              ))}
            </p>
          ) : (
            <div className="q-muted q-pr-meta">
              {summary && state ? (
                <>
                  <span className={`q-badge ${state.tone}`} style={{ height: 18 }}>
                    {state.label}
                  </span>
                  <span className="mono text-xs">{summary.head_branch}</span> →{" "}
                  <span className="mono text-xs">{summary.base_branch}</span> ·{" "}
                </>
              ) : (
                <>{unknown(220)} · </>
              )}
              {pr ? t("detail.commits", { count: pr.commits }) : unknown(56)} ·{" "}
              {opened ?? unknown(150)} · {onForge}
            </div>
          )}
          <RouteNote route={route} />
        </div>
        {fresh && pr && account && caps?.pull_request_actions ? (
          <StackMenu
            summary={pr.summary}
            accountId={account.account_id}
            onOpenPr={onOpenPr}
            onChanged={() => refreshInPlace(true)}
          />
        ) : null}
        {fresh && pr && account && caps?.pull_request_actions ? (
          <PrActions
            summary={pr.summary}
            accountId={account.account_id}
            signal={`${pr.summary.updated_at} ${pr.summary.state} ${checks?.state ?? ""}`}
            {...(panel ? { elsewhere: PANEL_ACTIONS } : {})}
            held={acting !== null || inDoubt || oldFiles}
            begin={(action) => beginPrWrite(place, "act", action)}
            end={(action, cause) =>
              endAct({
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
        {summary ? (
          <a
            className="q-btn secondary"
            href={summary.web_url}
            target="_blank"
            rel="noopener noreferrer"
          >
            <ExternalLinkIcon className="q-icon s14" aria-hidden />
            {t("detail.openOn", { forge: forgeLabel(repo.forge) })}
          </a>
        ) : null}
      </header>

      {/* Named here, beside what is busy: the frame's own bars say nothing. */}
      {pr || failed ? null : <LoadingAnnouncement label={t("loading")} />}
      <div className="q-page">
        {error && pr ? (
          <p className="q-pr-stale" role="alert">
            {t("detail.notRead", { number })} {error}{" "}
            <ActButton
              className="q-link"
              busy={loading}
              onClick={() => setDetailNonce((value) => value + 1)}
            >
              {t("common:retry")}
            </ActButton>
          </p>
        ) : null}
        {failed ? (
          <div className="q-center-empty">
            <div className="q-empty w-105">
              <CircleAlertIcon className="q-icon s22 q-danger" strokeWidth={1.5} aria-hidden />
              <h3>{t("detail.failed")}</h3>
              <p>{error}</p>
              <div className="flex gap-1.5 justify-center">
                <button type="button" className="q-btn secondary" onClick={onBack}>
                  {t("detail.back")}
                </button>
                <ActButton className="q-btn secondary" busy={loading} onClick={retryPage}>
                  {t("common:retry")}
                </ActButton>
              </div>
            </div>
          </div>
        ) : null}
        <div className="q-pr-cols" hidden={failed}>
          <div className="q-pr-main">
            <Tabs
              className="mb-5 border-b border-border"
              value={tab}
              onValueChange={(value) => {
                if (value) onTab(value as PrTab);
              }}
            >
              <TabsList aria-label={t("tabs.label")} className="-mb-px gap-5 overflow-x-auto">
                <TabsTab value="conversation">
                  {t("tabs.conversation")}
                  <Count value={talk} />
                </TabsTab>
                <TabsTab value="guide">{t("tabs.guide")}</TabsTab>
                <TabsTab value="commits">
                  {t("tabs.commits")}
                  <Count value={commits?.commits.length ?? pr?.commits ?? null} />
                </TabsTab>
                <TabsTab value="checks">
                  {t("tabs.checks")}
                  <Count value={checks?.total ?? null} />
                </TabsTab>
                {caps?.pull_request_artifacts ? (
                  <TabsTab value="artifacts">{t("tabs.artifacts")}</TabsTab>
                ) : null}
                <TabsTab value="files">
                  {t("tabs.files")}
                  <Count
                    value={!pr ? null : pr.changed_files_known ? pr.changed_files : "—"}
                    title={!pr || pr.changed_files_known ? undefined : t("tabs.filesUnknown")}
                  />
                </TabsTab>
              </TabsList>
            </Tabs>

            {tab === "conversation" ? (
              <>
                <div className="q-cmt" style={{ paddingTop: 0 }}>
                  <div className="q-cmt-h">
                    {summary ? (
                      <>
                        <EntityAvatar
                          seed={userSeed(summary.author)}
                          kind="user"
                          label={summary.author}
                          size={18}
                        />
                        <b>{summary.author}</b>
                      </>
                    ) : (
                      <>
                        <Skeleton shape="circle" width={18} height={18} />
                        {unknown(80)}
                      </>
                    )}{" "}
                    · {pr ? formatAge(pr.created_at) : unknown(28)}
                  </div>
                  {pr ? (
                    <SubjectText
                      discussion={discussion}
                      subject={{ type: "pull_request" }}
                      text={pr.body}
                      empty={<p className="q-faint">{t("conversation.noDescription")}</p>}
                    />
                  ) : (
                    <div className="q-skel-wait" aria-busy="true">
                      <SkeletonText lines={4} />
                    </div>
                  )}
                </div>

                {!comments && !commentsError ? (
                  <TabLoading kind="comments" label={t("conversation.loading")} />
                ) : !comments && commentsError ? (
                  <TabError
                    title={t("conversation.failed")}
                    message={commentsError}
                    busy={commentsLoading}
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
                        <ThreadQuote
                          file={diffFiles.find((file) => file.path === thread.path)}
                          line={thread.line}
                        />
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
                              <ActButton
                                className="q-btn primary"
                                busy={writes.has(`reply:${thread.thread_id}`)}
                                disabled={!fresh || drafts.read(thread.thread_id).trim() === ""}
                                onClick={() => void submitReply(thread)}
                              >
                                <SwapLabel
                                  on={writes.has(`reply:${thread.thread_id}`) ? 1 : 0}
                                  labels={[
                                    t("conversation.sendReply"),
                                    t("conversation.sendingReply"),
                                  ]}
                                />
                              </ActButton>
                              <button
                                type="button"
                                className="q-btn ghost"
                                onClick={(event) => {
                                  // The box goes away with the focus in it.
                                  event.currentTarget
                                    .closest(".q-cmt")
                                    ?.querySelector<HTMLElement>("[data-reply]")
                                    ?.focus({ preventScroll: true });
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
                            data-reply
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
                            <ActButton
                              className="q-btn secondary"
                              busy={acting === `thread:${thread.thread_id}`}
                              disabled={
                                settling || acting !== null || !offered.resolve_threads.available
                              }
                              aria-describedby={resolveBlock ? resolveWhy : undefined}
                              onClick={() =>
                                void act({
                                  type: "resolve_thread",
                                  thread_id: thread.thread_id,
                                  resolved: !thread.resolved,
                                })
                              }
                            >
                              <SwapLabel
                                on={thread.resolved ? 1 : 0}
                                labels={[t("conversation.resolve"), t("conversation.unresolve")]}
                              />
                            </ActButton>
                          ) : null}
                          <ActButton
                            className="q-btn secondary"
                            busy={handoff === thread.thread_id}
                            disabled={!fresh || handBusy || !agentThread || handoffNeeds !== null}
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
                            <SwapLabel
                              on={handoff === thread.thread_id ? 1 : 0}
                              labels={[t("conversation.handToAgent"), t("conversation.handing")]}
                            />
                          </ActButton>
                        </div>
                      </div>
                    ))}

                    {comments && commentsError ? (
                      <p className="q-pr-why" role="status">
                        {t("conversation.notRead")} {commentsError}{" "}
                        <ActButton
                          className="q-link"
                          busy={commentsLoading}
                          onClick={() => setCommentsNonce((value) => value + 1)}
                        >
                          {t("common:retry")}
                        </ActButton>
                      </p>
                    ) : null}
                    {/* Nothing is sent from what an earlier visit read. */}
                    {prRound === 0 ? null : (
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
                                !event.nativeEvent.isComposing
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
                                disabled={commentBusy || settling}
                                body={commentDraft.trim()}
                                why={reviewWhy}
                                onAct={(action) => void act(action)}
                              />
                            ) : null}
                            <ActButton
                              className="q-btn primary"
                              busy={commentBusy}
                              disabled={!fresh || commentDraft.trim() === "" || acting !== null}
                              onClick={() => void submitComment()}
                            >
                              <MessageSquareTextIcon className="q-icon s14" aria-hidden />
                              <SwapLabel
                                on={commentBusy ? 1 : 0}
                                labels={[t("conversation.comment"), t("conversation.posting")]}
                              />
                            </ActButton>
                          </div>
                        </div>
                        {offered && summary ? (
                          <BlockReasons
                            id={reviewWhy}
                            pr={summary}
                            blocks={[offered.approve.block, offered.request_changes.block]}
                            hint={
                              offered.request_changes.available && commentDraft.trim() === ""
                                ? t("actions.requestNeedsBody")
                                : null
                            }
                          />
                        ) : null}
                      </div>
                    )}
                  </>
                )}
              </>
            ) : null}

            {tab === "guide" ? (
              !pr ? (
                <TabLoading kind="commits" label={t("loading")} />
              ) : guideSource ? (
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
              <div aria-busy={(commits !== null && commitsLoading) || undefined}>
                {!commits && !commitsError ? (
                  <TabLoading kind="commits" label={t("commits.loading")} />
                ) : !commits && commitsError ? (
                  <TabError
                    title={t("commits.failed")}
                    message={commitsError}
                    busy={commitsLoading}
                    onRetry={() => setCommitsNonce((value) => value + 1)}
                  />
                ) : commits && commits.commits.length > 0 ? (
                  <>
                    {commitsError ? (
                      <NotReadAgain
                        message={commitsError}
                        busy={commitsLoading}
                        onRetry={() => setCommitsNonce((value) => value + 1)}
                      />
                    ) : null}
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
              <div aria-busy={(checks !== null && checksLoading) || undefined}>
                {!checks && !checksError ? (
                  <TabLoading kind="checks" label={t("checks.loading")} />
                ) : !checks && checksError ? (
                  <TabError
                    title={t("checks.failed")}
                    message={checksError}
                    busy={checksLoading}
                    onRetry={() => setChecksNonce((value) => value + 1)}
                  />
                ) : checks ? (
                  <>
                    {checksError ? (
                      <NotReadAgain
                        message={checksError}
                        busy={checksLoading}
                        onRetry={() => setChecksNonce((value) => value + 1)}
                      />
                    ) : null}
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
                      held={!fresh}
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
              pr ? (
                <PrArtifacts
                  repo={repo}
                  number={number}
                  accountId={accountId}
                  head={pr.summary.head_sha ?? null}
                  commits={commits?.commits ?? []}
                />
              ) : (
                <TabLoading kind="commits" label={t("loading")} />
              )
            ) : null}

            {tab === "files" ? (
              <div aria-busy={(diff !== null && diffReading) || undefined}>
                {!diff && diffError ? (
                  <TabError
                    title={t("files.failed")}
                    message={diffError}
                    busy={diffReading}
                    onRetry={() => setDiffNonce((value) => value + 1)}
                  />
                ) : !diff ? (
                  <TabLoading kind="files" label={t("files.loading")} />
                ) : (
                  <>
                    {diffError ? (
                      <NotReadAgain
                        message={diffError}
                        busy={diffReading}
                        onRetry={() => setDiffNonce((value) => value + 1)}
                      />
                    ) : null}
                    {guideSource && pr ? (
                      <GuideBar
                        repo={repo}
                        number={number}
                        source={guideSource}
                        head={pr.summary.head_sha}
                        revision={revision}
                        files={diffFiles}
                        onJump={openFile}
                        onOpenGuide={() => onTab("guide")}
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
                        head={reviewHead}
                        held={settling}
                        files={diffFiles}
                        more={diffPage?.has_more ?? false}
                        onOpenFile={openFile}
                      />
                    </div>
                    {diffFiles.map((file) => (
                      <PrFile
                        key={file.path}
                        file={file}
                        state={viewed.state(file)}
                        folded={viewed.folded(file)}
                        held={!fresh || oldFiles}
                        onSet={viewed.set}
                        onOpen={viewed.setOpen}
                        drafted={draftsByPath.get(file.path) ?? NO_COMMENTS}
                        draft={draftReview.lines}
                        head={
                          discussion.tools?.verdicts.length ? (pr?.summary.head_sha ?? null) : null
                        }
                      />
                    ))}
                    {diffLoading ? <TabLoading kind="files" label={t("files.loading")} /> : null}
                    {diffPage?.has_more ? (
                      <div className="py-3 px-0">
                        <ActButton
                          className="q-btn secondary"
                          busy={diffLoading}
                          disabled={diffReading}
                          onClick={() => void loadMoreDiff()}
                        >
                          {t("files.loadMore")}
                        </ActButton>
                      </div>
                    ) : null}
                  </>
                )}
              </div>
            ) : null}
          </div>

          <aside className="q-pr-side">
            {mergeable ||
            labels.length > 0 ||
            discussion.tools?.can_label ||
            (panel && (inDoubt ? loading : summary?.state !== "merged")) ? (
              <div className="q-side-sec">
                {mergeable ? (
                  <h3>
                    <span>{t("side.merge")}</span>
                    <span className={mergeable.tone === "ok" ? "q-ok" : "q-warn"}>
                      {mergeable.label}
                    </span>
                  </h3>
                ) : null}
                {panel && !summary ? (
                  <Skeleton shape="block" height={28} className="q-skel-wait" />
                ) : panel && summary ? (
                  <PrActionsPanel
                    pr={summary}
                    actions={fresh ? actions : null}
                    checks={checks}
                    error={actionsError}
                    settling={settling}
                    moved={moved}
                    doubt={inDoubt ? (loading ? "reading" : "failed") : null}
                    acting={acting}
                    onAct={(action) => void act(action)}
                    onReload={retryPage}
                    onRetry={() => setActionsNonce((value) => value + 1)}
                  />
                ) : null}
                {labels.length > 0 ? (
                  <div className="q-pr-labels">
                    {labels.map((label) => (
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
                  labels={labels}
                />
              </div>
            ) : null}
            <div className="q-side-sec" hidden={tab === "checks"}>
              <h3>
                <span>{t("side.checks")}</span>
                <span>
                  {checks
                    ? t("side.passedOf", {
                        passed: formatNumber(checks.passed),
                        total: formatNumber(checks.total),
                      })
                    : checksError
                      ? t("common:unknown")
                      : null}
                </span>
              </h3>
              {!checks && !checksError ? (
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
                <ChecksActions
                  checks={checks}
                  busy={rerunBusy}
                  held={!fresh}
                  onRerun={rerunFailed}
                />
              ) : null}
            </div>
            <div className="q-side-sec">
              <h3>
                <span>{t("side.reviews")}</span>
              </h3>
              {!pr ? (
                failed ? null : (
                  <div className="q-chk q-skel-wait">
                    <Skeleton shape="circle" width={14} height={14} />
                    <span className="grow">
                      <Skeleton width="52%" height={10} />
                    </span>
                  </div>
                )
              ) : pr.reviewers.length === 0 ? (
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
                reviews={pr?.reviewers ?? NO_REVIEWS}
              />
              <DiscussionError discussion={discussion} />
              <div className="mt-2">
                <ReviewButton
                  discussion={discussion}
                  draft={draftReview}
                  head={reviewHead}
                  held={settling}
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
              {linkedThreads === null ? (
                <div className="q-chk q-skel-wait">
                  <Skeleton width="60%" height={10} />
                </div>
              ) : linkedThreads.length === 0 ? (
                <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                  {t("side.noLinkedThreads")}
                </p>
              ) : (
                linkedThreads.map((link) => (
                  <ThreadLine key={link.thread_id} threadId={link.thread_id} title={link.title}>
                    {link.watching ? (
                      <EyeIcon
                        className="q-icon s14 q-faint"
                        strokeWidth={1.5}
                        aria-label={t("side.watching")}
                      />
                    ) : null}
                  </ThreadLine>
                ))
              )}
            </div>
            <div className="q-side-sec" style={{ border: 0 }}>
              <h3>
                <span>{t("side.agentThread")}</span>
              </h3>
              {agentThread ? (
                <ThreadLine threadId={agentThread.thread_id} title={agentThread.title} place />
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
                <ActButton
                  className="q-btn ghost"
                  busy={handoff === "general"}
                  disabled={!fresh || handBusy || !agentThread || handoffNeeds !== null}
                  onClick={() => void handToAgent(null)}
                >
                  <HandIcon className="q-icon s14" aria-hidden />
                  <SwapLabel
                    on={handoff === "general" ? 1 : 0}
                    labels={[t("side.handPr"), t("conversation.handing")]}
                  />
                </ActButton>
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
                      disabled={settling || startBlock !== null}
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
      {pr && !fresh && loading ? <RefreshingNote /> : null}
    </main>
  );
}
