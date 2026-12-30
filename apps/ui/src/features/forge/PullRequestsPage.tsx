import "@/styles/pages.css";
import "@/styles/viewParts.css";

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
  useReducer,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { EmptyState } from "@/components/common/EmptyState";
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
import { HeldButton } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import { PrActions } from "@/features/forge/actions/PrActions";
import { hasNoActions, NEEDS_REVIEWS, PANEL_ACTIONS } from "@/features/forge/actions/plan";
import { PrArtifacts } from "@/features/forge/artifacts";
import { draftPlace, useCommentDrafts } from "@/features/forge/commentDrafts";
import {
  type DraftComment,
  rowsOf,
  sitsOn,
  useDraftReview,
} from "@/features/forge/discussion/draftReview";
import { type KeptPlace, type KeptText, KeptTexts } from "@/features/forge/discussion/KeptTexts";
import { isOnRow, type KeptLine, NEW, useKeptLines } from "@/features/forge/discussion/keptText";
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
import { type LateRefusal, usePrList } from "@/features/forge/list/usePrList";
import { useRowActions } from "@/features/forge/list/useRowActions";
import { useRowIntent } from "@/features/forge/list/useRowIntent";
import { useOpenSource } from "@/features/forge/openFrom";
import {
  actingName,
  BlockReasons,
  PartialReviews,
  PrActionsPanel,
  ReviewButtons,
} from "@/features/forge/PrActions";
import {
  mayNotRead,
  type PrKeptPart,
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
import {
  type Code,
  isBehind,
  mayAct,
  NOTHING,
  type Part,
  type PrAct,
  type Press,
  type PrReads,
  type ReadSource,
  type ReadStamp,
  remembered,
  sameCommit,
  sameDiff,
  sameSource,
  unknownHead,
} from "@/features/forge/reads";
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
import { frontApi } from "@/features/forge/route/request";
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
  type PatchRow,
  parsePatch,
  removeComment,
  requiredMark,
  rerunAction,
  reviewChip,
  reviewVerdict,
  shortSha,
  stateLabel,
  summaryChecksLabel,
} from "@/features/forge/store";
import { useVisit } from "@/features/forge/visit";
import { WriteUnconfirmedError, wasRefused } from "@/features/forge/writeOnce";
import { isConflict, NO_MESSAGE, unconfirmedPush } from "@/features/git-actions/chain";
import { lacksDestination, placeKey, sameRepo } from "@/features/git-actions/logic";
import { NoDestination } from "@/features/git-actions/NoDestination";
import { placeText } from "@/features/git-actions/place";
import { useTrackerReads } from "@/features/issues/useTrackerReads";
import { useProjects } from "@/features/projects/store";
import type {
  ForgeAccount,
  ForgeCheckStatus,
  ForgeChecks,
  ForgeComment,
  ForgeCommentPage,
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
} from "@/gen";
import { dropEmptyFields, useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { usePress } from "@/hooks/use-press";
import { glyphForThread } from "@/lib/agentGlyph";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { userSeed } from "@/lib/entities";
import { formatAge, formatList, formatNumber } from "@/lib/i18n";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { joinSentences } from "@/lib/i18n/sentences";
import { trimMessage } from "@/lib/messageText";
import { useBackLayer } from "@/lib/platform/backStack";
import { formDrafts } from "@/lib/sideDrafts";
import { isImeKey } from "@/lib/softwareKeyboard";
import {
  clientFor,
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
 * checkout of it, else where the latest thread in it works. `from` is that
 * thread's workspace, whose remotes said so.
 */
function startFolder(
  repo: ForgeRepoRef,
  projects: readonly Project[],
  threads: readonly PrThread[],
): { host: string; workspace: string; from: string | null } | null {
  const host = URL.canParse(repo.base_url) ? new URL(repo.base_url).host : "";
  const name = `${host}/${repo.owner}/${repo.repo}`.toLowerCase();
  const project = projects.find((item) => item.git && item.repo?.toLowerCase() === name);
  if (project) return { host: project.host, workspace: project.path, from: null };
  const thread = threads[0];
  return thread
    ? {
        host: thread.host,
        workspace: thread.project_path ?? thread.workspace_path,
        from: thread.workspace_path,
      }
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

/** What a re-run runs again (`ForgeCheckStatus::is_failure`). */
const FAILED: ReadonlySet<ForgeCheckStatus> = new Set(["failure", "timed_out", "cancelled"]);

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
  const press = usePress();
  return (
    <>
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
          <ActButton
            className="q-btn ghost"
            disabled={blocked || held}
            busy={busy}
            // A yes to the failures of the commit that is shown, not of a later one.
            {...press.button(
              JSON.stringify([
                [checks.repo, checks.number, checks.head_sha],
                [checks.failed, rerun.kind === "ready" && rerun.head],
                checks.checks.filter(({ status }) => FAILED.has(status)).map(({ name }) => name),
              ]),
              { onClick: onRerun },
            )}
          >
            <SwapLabel
              on={busy ? 1 : 0}
              labels={[t("checks.rerunFailed"), t("checks.rerunning")]}
            />
          </ActButton>
        </span>
      </div>
      {rerun.kind === "ready" && rerun.head === null ? (
        <p className="q-pr-why">
          {t("checks.rerunsNewest", { commit: shortSha(checks.head_sha) })}
        </p>
      ) : null}
    </>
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

/** Which pull requests the list shows. */
function ListFilter({
  lists,
  value,
  onChange,
}: {
  lists: readonly PrList[];
  value: PrList;
  onChange?: (list: PrList) => void;
}) {
  const { t } = useTranslation("pullRequests");
  return (
    <SegmentedControl
      className="max-[760px]:order-last max-[760px]:basis-full max-[760px]:overflow-x-auto max-[760px]:[scrollbar-width:none] max-[760px]:[&>[data-slot=segmented-control-item]]:flex-1"
      aria-label={t("filters.label")}
      value={value}
      onValueChange={(next) => {
        if (next) onChange?.(next as PrList);
      }}
    >
      {lists.map((key) => (
        <SegmentedControlItem key={key} value={key}>
          {t(`filters.${key}`)}
        </SegmentedControlItem>
      ))}
    </SegmentedControl>
  );
}

const outOfReach = () => undefined;

/**
 * The list before anything is known of it. What does not depend on an answer is
 * the real thing, out of reach: the filters take a line of their own up to
 * 760 px, and the rows below stay where they first stood.
 */
function PrSkeleton({ list, refine }: { list: PrList; refine: PrRefine }) {
  const { t } = useTranslation("pullRequests");
  const isPhone = useIsPhone();
  // "This branch" is offered once a thread with a branch is known.
  const shown = FILTERS.includes(list) ? list : "open";
  return (
    <main className="q-main" aria-label={t("title")}>
      {isPhone ? <PhoneLargeTitle title={t("title")} /> : null}
      <header className="q-page-head q-pr-list-head">
        {isPhone ? null : <h1>{t("title")}</h1>}
        <Skeleton width={96} height={9} className="q-skel-wait" />
        <span className="grow" />
        <div className="contents" inert aria-hidden>
          <ListFilter lists={FILTERS} value={shown} />
          <button type="button" className="q-btn secondary" disabled>
            <GitPullRequestIcon className="q-icon s14" aria-hidden /> {t("open.button")}
          </button>
          {isPhone ? null : (
            <button type="button" className="q-ibtn" aria-label={t("refresh")}>
              <RefreshCwIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          )}
        </div>
      </header>
      <div className="q-scroll q-scroll-mid">
        <div className="contents" inert aria-hidden>
          <PrListTools
            list={shown}
            lists={FILTERS}
            refine={refine}
            onRefine={outOfReach}
            onApply={outOfReach}
          />
        </div>
        <LoadingState className="q-rows q-pr-rows" label={t("loading")}>
          <PrRowsSkeleton rows={5} />
        </LoadingState>
      </div>
    </main>
  );
}

function EmptyForge({ onSettings }: { onSettings: () => void }) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-page">
      <EmptyState
        fill
        icon={GitPullRequestIcon}
        title={t("noForge.title")}
        description={t("noForge.body")}
        action={
          <button type="button" className="q-btn primary" onClick={onSettings}>
            {t("noForge.action")}
          </button>
        }
      />
    </div>
  );
}

function NoRepo({ onSettings }: { onSettings: () => void }) {
  const { t } = useTranslation("pullRequests");
  return (
    <div className="q-page">
      <EmptyState
        fill
        icon={GitPullRequestIcon}
        title={t("noRepo.title")}
        description={t("noRepo.body")}
        action={
          <button type="button" className="q-btn secondary" onClick={onSettings}>
            {t("noRepo.action")}
          </button>
        }
      />
    </div>
  );
}

/**
 * Accounts, repositories and pull requests are read through the computer in
 * front, so another one starts afresh. A client that was replaced for the same
 * computer (a sign-in, a pairing) keeps the page, with what is typed on it, but
 * nothing the old one read.
 */
export function PullRequestsPage() {
  const client = useSyncExternalStore(onClientChange, getClient, getClient);
  const { owner, key } = useVisit(client, false);
  return <PullRequests key={key} client={client} memory={prMemory(client, owner)} />;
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
  /** The client that said so on this visit; until then the accounts are remembered. */
  const [accessBy, setAccessBy] = useState<ReinClient | null>(null);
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
    const asked = getClient();
    const { era } = memory;
    frontApi()
      .accounts()
      .then((result) => {
        if (cancelled) return;
        setAccess(memory.keepAccess(result));
        setAccessBy(asked);
        setAccountsError(null);
        setLoadingAccounts(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) {
          // Another visit would start with what was read.
          if (mayNotRead(cause)) memory.forgetLateAccess(era);
          return;
        }
        if (mayNotRead(cause)) {
          memory.forgetAccess();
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
  const {
    remotes: workspaceRepos,
    readBy,
    settled,
  } = useWorkspaceRemotes({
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
  // Grows with each refusal, and with an account that may do something else.
  // What was asked for before is not current after it, whichever read said so.
  // It is the client's, so a layout that mounts the page again starts from it.
  const era = store?.era ?? 0;
  const [, redraw] = useReducer((count: number) => count + 1, 0);
  const readsWith = useLatest(() => {
    const now = route.machine === null ? getClient() : clientFor(route.machine);
    return { client: now, account: accountId, era: now ? prMemory(now).era : 0 };
  });
  const onRefused = useLatest((late?: LateRefusal) => {
    if (late) {
      late.memory.forgetLate(late.era, late.account, late.repo);
      return;
    }
    if (repo) store?.forgetRepo(accountId, repo);
    // Not even the row's title, which the open pull request was shown with.
    setOpened((current) => current && { ...current, summary: null });
    redraw();
  });
  const list = usePrList({
    memory: store,
    route,
    repo,
    list: filter,
    branch: filter === "branch" ? threadBranch : null,
    active: !onDetail,
    session,
    round: reloadNonce,
    refusals: era,
    source: () => ({ ...readsWith.current(), subject: repo ? repoKey(repo) : "" }),
    onRefused: (late) => onRefused.current(late),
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

  const reload = useCallback(() => setReloadNonce((value) => value + 1), []);
  // The refused read may be of a visit before this one. What is on screen is all read
  // again, and says for itself whether it may stay.
  useEffect(() => {
    if (!store) return;
    store.onLateEra.add(reload);
    return () => {
      store.onLateEra.delete(reload);
    };
  }, [store, reload]);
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
    guard: list.guard,
    onUnconfirmed: (prs) => {
      for (const pr of prs) store?.forgetDetail(placeOf(pr));
      reload();
    },
    onReadFailed: (pr, account, cause) => {
      if (mayNotRead(cause)) store?.forgetLate(store.era, account, pr.repo);
    },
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
  // The press comes before the click that opens a row: its pull request is read
  // from then on, unless the link has no room for a guess.
  const intent = useRowIntent<ForgePrSummary>(
    (pr) => {
      const connected = route.client?.getSnapshot();
      if (accountStatus !== "ready" || !store || !connected) return;
      if (connected.status !== "online" || limitThreadReads(connected)) return;
      let { era } = store;
      store.ahead.start(
        placeOf(pr),
        () => {
          era = store.era;
          return route.api().getPr(pr.repo, pr.number, accountId);
        },
        (cause) => {
          if (!mayNotRead(cause)) return;
          onRefused.current({ memory: store, era, account: accountId, repo: pr.repo });
        },
      );
    },
    () => store?.ahead.leave(),
  );

  // Read again after a dropped connection, the accounts already here stay, and
  // with them the page and what is being written on it.
  if (accountsError && !access && !route.away) {
    return (
      <main className="q-main" aria-label={t("title")}>
        <div className="q-page">
          <EmptyState
            fill
            tone="error"
            icon={CircleAlertIcon}
            title={t("accountsFailed")}
            description={accountsError}
            action={
              <ActButton className="q-btn secondary" busy={loadingAccounts} onClick={reload}>
                {t("common:retry")}
              </ActButton>
            }
          />
        </div>
      </main>
    );
  }
  if (loadingAccounts && !access) return <PrSkeleton list={filter} refine={refine} />;
  if (!canRead && route.reading) return <PrSkeleton list={filter} refine={refine} />;
  if (!canRead) return <EmptyForge onSettings={openSettings} />;

  if (!repo) {
    if (!settled) return <PrSkeleton list={filter} refine={refine} />;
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
          {/* The picker says it too: one of them is enough where the line is short. */}
          <span className={cn("q-faint text-xs", repos.length > 1 && "max-[760px]:hidden")}>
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
          <ListFilter lists={filters} value={filter} onChange={setFilter} />
          <OpenPrButton
            key={repoKey(repo)}
            repo={repo}
            threads={branchThreads}
            defaultBranch={defaultBranch}
            accounts={accountsForRepo(access?.accounts ?? [], repo)}
            mayOpen={(workspace) => {
              const now = getClient();
              return accessBy === now && readBy.get(workspace) === now;
            }}
            onOpened={(pr, shown, by) => {
              // The list may be another repository's or another computer's by
              // now, and the person may be reading something else.
              if (!shownRepo.current || !sameRepo(shownRepo.current, repo)) return;
              if (readsWith.current().client !== by) return;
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
          className="q-scroll q-scroll-mid"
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
            <EmptyState
              fill
              tone="error"
              icon={CircleAlertIcon}
              title={t("listFailed")}
              description={list.error.message}
              action={
                <ActButton className="q-btn secondary" busy={listLoading} onClick={reload}>
                  {t("common:retry")}
                </ActButton>
              }
            >
              <KeptTexts account={accountId} repo={repo} number={null} />
            </EmptyState>
          ) : listLoading && list.rows.length === 0 ? (
            <LoadingState className="q-rows q-pr-rows" label={t("loading")}>
              <PrRowsSkeleton rows={5} />
            </LoadingState>
          ) : list.rows.length === 0 ? (
            <EmptyState
              fill
              icon={GitPullRequestIcon}
              title={
                filter === "review"
                  ? t("empty.review")
                  : filter === "branch"
                    ? t("empty.branch")
                    : t("empty.open")
              }
              description={
                filter === "mine"
                  ? t("empty.mineBody")
                  : filter === "review"
                    ? t("empty.reviewBody")
                    : filter === "branch"
                      ? threadBranch
                        ? t("empty.branchBody", { branch: threadBranch })
                        : t("empty.thisBranchBody")
                      : t("empty.openBody")
              }
            />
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
                const review = reviewChip(reviewVerdict(pr));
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
            readBy={readBy}
            readsWith={readsWith}
            refusals={era}
            onRefused={onRefused}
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
  mayOpen,
  onOpened,
}: {
  repo: ForgeRepoRef;
  /** Threads whose branch can become a pull request on `repo`. */
  threads: PrThread[];
  defaultBranch: string | null;
  /** The accounts for `repo` on the computer in front, which opens it. */
  accounts: ForgeAccount[];
  /** Whether the accounts and this workspace's remotes were read on this visit. */
  mayOpen: (workspace: string) => boolean;
  /** `shown`: the dialog it was opened from is still there. */
  onOpened: (pr: ForgePullRequest, shown: boolean, by: ReinClient) => void;
}) {
  const { t } = useTranslation(["pullRequests", "common", "dialogs"]);
  const { t: placeT } = useTranslation("dialogs");
  const [open, setOpen] = useState(false);
  /**
   * What the dialog opens from. It stays with this thread and branch: it never
   * stands for another one because the thread changed branch or went.
   */
  const [head, setHead] = useState<PrHead | null>(null);
  const chosen = useLatest(head);
  const [busy, setBusy] = useState(false);
  /** The dialog on screen, for an answer that outlives it. */
  const shown = useRef<object | null>(null);
  useEffect(
    () => () => {
      shown.current = null;
    },
    [],
  );
  const from = threads.find(
    (item) => item.thread_id === head?.threadId && item.branch === head.branch,
  );
  const ready = from !== undefined;
  const { source, moved, check, lookAgain } = useOpenSource(
    open && from ? { threadId: from.thread_id, workspace: from.workspace_path } : null,
    repo,
  );
  const status = "status" in source ? source.status : null;
  /** The thread's own word can be older than its checkout. */
  const strayed = status !== null && status.branch !== head?.branch;
  const sendable = source.kind === "ready" && !strayed && moved === null ? source : null;
  const allowed = useLatest(() =>
    from !== undefined && mayOpen(from.workspace_path) ? sendable : null,
  );
  /**
   * What the request goes through, when the accounts, the remotes and the branch
   * were read by it, and what it is held to: the commit and the place on screen.
   */
  const pressOpen = () => {
    const from = allowed.current();
    const by = getClient();
    return from && from.by === by ? { api: frontApi(), by, expect: from.pin } : null;
  };
  const press = usePress();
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
    const go = head && pressOpen();
    if (!head || !go) return;
    const dialog = shown.current;
    const sent = written.read();
    /** Whether the dialog still shows what this was sent from, through the same client. */
    const same = () =>
      dialog !== null &&
      shown.current === dialog &&
      getClient() === go.by &&
      chosen.current?.threadId === head.threadId &&
      chosen.current.host === head.host;
    setBusy(true);
    try {
      const pr = await go.api.openPr(head.threadId, repo, title, body, base, false, go.expect);
      pushToast({
        title: t("open.opened", { repo: `${repo.owner}/${repo.repo}`, number: pr.summary.number }),
        variant: "success",
      });
      written.clear(sent);
      const here = dialog !== null && shown.current === dialog;
      if (here) close();
      onOpened(pr, here, go.by);
    } catch (cause) {
      const uncertain = unconfirmedPush(cause);
      const reason = cause instanceof Error ? cause.message : String(cause);
      pushToast({
        title: t(uncertain ? "dialogs:git.unconfirmed" : "open.failed"),
        description: uncertain ? `${reason} ${t("dialogs:git.pushUnconfirmed")}` : reason,
        variant: "error",
      });
      // Something moved, or nobody knows: say what is different. Nothing is sent
      // again by itself. Another thread's reading is left alone: this says nothing
      // about it.
      if ((uncertain || isConflict(cause)) && same()) check();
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
    : !ready || strayed
      ? t(first ? "open.moved" : "open.movedNoThread", { branch: head.branch })
      : refused;

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : close())}>
      <HeldButton
        className="q-btn secondary"
        disabled={!first || !mayOpen(first.workspace_path)}
        reason={refused}
        onClick={start}
      >
        <GitPullRequestIcon className="q-icon s14" aria-hidden /> {t("open.button")}
      </HeldButton>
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
          {/* Two lines from the start, so what is under it stays. */}
          <div className="q-pr-why q-pr-from" role="status">
            {moved ? (
              <>
                {t(`dialogs:git.moved.${moved}`)}{" "}
                <button type="button" className="q-link" onClick={lookAgain}>
                  {t("dialogs:git.lookAgain")}
                </button>
              </>
            ) : source.kind === "reading" ? (
              t("open.reading")
            ) : source.kind === "failed" ? (
              <>
                {t("open.notRead", {
                  error: source.error === NO_MESSAGE ? t("dialogs:git.failed") : source.error,
                })}{" "}
                <button type="button" className="q-link" onClick={lookAgain}>
                  {t("common:retry")}
                </button>
              </>
            ) : source.kind === "locked" ? (
              <>
                {t("dialogs:git.indexLocked", { path: source.path })}{" "}
                <button type="button" className="q-link" onClick={lookAgain}>
                  {t("common:retry")}
                </button>
              </>
            ) : source.kind === "elsewhere" ? (
              lacksDestination(source.status) ? (
                <NoDestination status={source.status} />
              ) : (
                t("open.elsewhere", {
                  where: source.status.push_target?.url ?? source.status.push_target?.remote ?? "",
                })
              )
            ) : (
              placeText(placeT, source.status)
            )}
          </div>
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
            disabled={
              blocked !== null ||
              !from ||
              !mayOpen(from.workspace_path) ||
              sendable === null ||
              title.trim() === "" ||
              base.trim() === ""
            }
            {...press.button(
              JSON.stringify([head?.threadId, placeKey(status), moved, title, body, base]),
              { onClick: () => void submit() },
            )}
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
const NO_LINES: KeptLine[] = [];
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
  readBy,
  readsWith,
  refusals,
  onRefused,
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
  /** Through which client each thread workspace's remotes were read on this visit. */
  readBy: ReadonlyMap<string, ReinClient>;
  /** The client, account and era a read or an action has at this moment. */
  readsWith: RefObject<() => Omit<ReadSource, "subject">>;
  /** How often access was refused on this page, by whichever read. */
  refusals: number;
  /** The forge refused the account here: nothing it read may stay, anywhere. */
  onRefused: RefObject<(late?: LateRefusal) => void>;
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
  // Every part comes with what it was read with; what an earlier visit left has
  // nothing. Whether something may be done is asked of those alone (`reads.ts`).
  const [header, setHeader] = useState(() => remembered(kept?.pr));
  const pr = header.value;
  /** The first read was refused: what was known before is not shown either. */
  const [refused, setRefused] = useState(false);
  const [talk, setTalk] = useState(() => remembered(kept?.comments));
  const comments = talk.value;
  const [run, setRun] = useState(() => remembered(kept?.checks));
  const checks = run.value;
  const [history, setHistory] = useState(() => remembered(kept?.commits));
  const commits = history.value;
  const [change, setChange] = useState(() => remembered(kept?.diff));
  const diffFiles = change.value?.files ?? NO_FILES;
  const diffPage = change.value?.page ?? null;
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
  // Which time the page asks for the commits the pull request has now. The
  // earlier files stay on screen until the new ones are there.
  const [round, setRound] = useState(1);
  const askedRound = useLatest(round);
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
  const [links, setLinks] = useState<{ list: PrLinkedThread[]; by: ReinClient } | null>(null);
  const linkedThreads = links?.list ?? null;
  const [chosenThreadId, setChosenThreadId] = useState<string | null>(null);
  const [offer, setOffer] = useState<Part<ForgePrActions>>(NOTHING);
  const actions = offer.value;
  const [actionsError, setActionsError] = useState<string | null>(null);
  /** rein has no such actions for this forge, whatever the daemon can do elsewhere. */
  const [actionless, setActionless] = useState(false);
  const [actionsNonce, setActionsNonce] = useState(0);
  const checkingTries = useRef(0);
  /** The next read may show the head it finds: the first one, and one the person asked for. */
  const takeHead = useRef(true);
  /** Every commit a part of this page has named, so a late one is not taken for news. */
  const heard = useRef(new Set<string>());
  /** Counts the reads of the pull request, so an older one never replaces a newer answer. */
  const detailRead = useRef(0);
  /**
   * What the changed files were last asked for. From the row alone the base commit
   * is not known: `beside` is the read of the pull request that was on its way
   * then, and the base it names is the one those files are of.
   */
  const diffAsked = useRef<{ nonce: number; of: ReadStamp; beside: number | null } | null>(null);
  /** What the header's action on its way was sent with; the slot holds one at a time. */
  const lifecycleFrom = useRef<ReadStamp | null>(null);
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
  const subject = prKey(repo, number);
  /** What a read or an action has at this moment, whatever the page last drew. */
  const live = useCallback(
    (): ReadSource => ({ ...readsWith.current(), subject }),
    [readsWith, subject],
  );
  /** Whether an answer still belongs here: neither the client nor the right to read it changed. */
  const lands = useCallback(
    (from: ReadSource) => {
      const now = live();
      return (
        from.era === now.era &&
        (from.client === null || now.client === null || from.client === now.client)
      );
    },
    [live],
  );
  const source: ReadSource = { client: route.client, account: accountId, subject, era: refusals };
  /** It was read on this visit. What it shows before that offers nothing. */
  const fresh = header.read !== null && sameSource(header.read, source);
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

  const shown = useLatest(fresh ? header : null);
  // The commit and base the page knows of. A diff does not say what it is of, so
  // one counts for a commit only when that commit was known as it was asked for
  // and is still the one afterwards. The row's own is known from the start; without
  // it, and for each later round, the pull request answers first.
  const code: (Code & { forgeHead?: string | null }) | null = fresh
    ? header.read && header.read.round === round
      ? header.read
      : null
    : header.read === null && round === 1 && summary?.head_sha
      ? { head: summary.head_sha, base: summary.base_branch, baseSha: null }
      : null;
  const codeNow = useLatest(code);
  const codeKey = code && JSON.stringify([code.head, code.base, code.baseSha]);
  const offerKey = code && JSON.stringify([code.head, code.base]);
  const stamp = useCallback(
    (of: Code | null = null): ReadStamp => ({
      ...live(),
      round: askedRound.current,
      head: of?.head ?? null,
      base: of?.base ?? null,
      baseSha: of?.baseSha ?? null,
    }),
    [live],
  );
  const seedNow = useLatest(seed);
  const shownRun = useLatest(run);
  const shownOffer = useLatest(offer);
  /** Of another commit than the header's: once its replacement failed, it says nothing here. */
  const isOther = useCallback(
    (read: ReadStamp | null) =>
      !read || (codeNow.current !== null && !sameCommit(read.head, codeNow.current.head)),
    [],
  );
  /** How often each part was refused: an answer asked for before that is not shown after it. */
  const partRefusals = useRef<Record<PrKeptPart, number>>({
    comments: 0,
    checks: 0,
    commits: 0,
    diff: 0,
  });
  /**
   * One read of `part`. Refused after this page was left, it takes the kept copy
   * along, which the next visit would start with. While it is on screen the page
   * hears the refusal itself.
   */
  const readPart = useCallback(
    <T,>(part: PrKeptPart, read: Promise<T>): Promise<T> => {
      const memory = store.current;
      return read.catch((cause: unknown) => {
        if (mayNotRead(cause) && !onScreen.current) memory?.forgetLatePart(place, part);
        throw cause;
      });
    },
    [place],
  );
  /** Whether the answer to a read of `part` that starts now, with `from`, still belongs here. */
  const landsPart = useCallback(
    (part: PrKeptPart, from: ReadSource) => {
      const at = partRefusals.current[part];
      return () => at === partRefusals.current[part] && lands(from);
    },
    [lands],
  );
  /**
   * The one way a part goes that the forge refuses now, by a token without the
   * scope for it. It goes from the screen and at once from the copy another visit
   * starts with, which else is only written once the pull request itself was read.
   */
  const refusePart = useCallback(
    (part: PrKeptPart) => {
      partRefusals.current[part] += 1;
      store.current?.forgetPart(place, part);
      const clear = { comments: setTalk, checks: setRun, commits: setHistory, diff: setChange };
      clear[part](NOTHING);
    },
    [place],
  );
  useEffect(() => {
    if (!memory) return;
    const again = {
      comments: setCommentsNonce,
      checks: setChecksNonce,
      commits: setCommitsNonce,
      diff: setDiffNonce,
    };
    const hear = (at: string, part: PrKeptPart) => {
      if (at !== place) return;
      // What is here can be from before that refusal: it is asked for once more.
      refusePart(part);
      again[part]((value) => value + 1);
    };
    memory.onLatePart.add(hear);
    return () => {
      memory.onLatePart.delete(hear);
    };
  }, [memory, place, refusePart]);
  const refusedHere = useRef(false);
  /** This read, or the list's, was refused: nothing here stays. */
  const drop = useCallback(() => {
    setHeader(NOTHING);
    setTalk(NOTHING);
    setRun(NOTHING);
    setChange(NOTHING);
    setOffer(NOTHING);
    setHistory(NOTHING);
    setLinks(null);
    setRefused(true);
  }, []);
  useEffect(() => {
    if (!ready) return;
    let cancelled = false;
    detailRead.current += 1;
    const read = detailRead.current;
    const from = stamp();
    const memory = store.current;
    const known = [...heard.current];
    const current = () => !cancelled && read === detailRead.current && lands(from);
    setLoading(true);
    // What a read replaces stays on screen until it answers, an error too. Every
    // tab owns its own request, so one failed request (a diff, a comment page)
    // cannot hide the PR header and the checks. The press that opened the page
    // may have started the first one already.
    const ahead = detailNonce === 0 ? store.current?.ahead.take(place) : null;
    (ahead ?? api().getPr(repo, number, accountId))
      .then((detail) => {
        if (!current()) return;
        const { base_branch: base } = detail.summary;
        // The list can be ahead of a read that began with the press. Once the
        // person asked for the commits there are now, the answer stands.
        const listed = seedNow.current;
        const forgeHead =
          listed && from.round === 1 && listed.updated_at > detail.summary.updated_at
            ? (listed.head_sha ?? detail.summary.head_sha)
            : detail.summary.head_sha;
        const pinned = takeHead.current ? undefined : shown.current?.value?.summary.head_sha;
        takeHead.current = false;
        const value = pinned === undefined ? detail : atHead(detail, pinned);
        const early = diffAsked.current;
        if (early?.beside === read) {
          const { base_sha: baseSha } = detail;
          diffAsked.current = { ...early, of: { ...early.of, baseSha }, beside: null };
          setChange((now) => (now.read ? { ...now, read: { ...now.read, baseSha } } : now));
        }
        setHeader({
          value,
          read: {
            ...from,
            head: value.summary.head_sha,
            base,
            baseSha: detail.base_sha,
            forgeHead,
            partialReviews: detail.summary.reviews_incomplete === true,
            passed: known.filter(
              (head) => !sameCommit(head, forgeHead) && !sameCommit(head, value.summary.head_sha),
            ),
          },
        });
        setRefused(false);
        setError(null);
        setInDoubt(false);
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (!onScreen.current && memory && mayNotRead(cause)) {
          onRefused.current({ memory, era: from.era, account: accountId, repo });
          return;
        }
        if (!current()) return;
        setError(errorMessage(cause));
        setLoading(false);
        if (mayNotRead(cause)) {
          // Not even what was read a moment ago stays, here or in memory.
          drop();
          refusedHere.current = true;
          onRefused.current();
        }
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, detailNonce, ready, place, stamp, lands, drop, onRefused]);
  const [refusalsSeen] = useState(() => ({ count: refusals, client: route.client }));
  const readAll = useLatest(() => retryPage());
  useEffect(() => {
    const { client, count } = refusalsSeen;
    if (!route.client || (client === route.client && count === refusals)) return;
    refusalsSeen.count = refusals;
    refusalsSeen.client = route.client;
    // Another client has a count of its own, and everything is read again for it.
    if (client !== route.client) return;
    if (refusedHere.current) {
      refusedHere.current = false;
      return;
    }
    // The list behind the page was refused: this read says for itself whether it is.
    drop();
    readAll.current();
  }, [refusals, refusalsSeen, route.client, drop]);

  // Linked threads are their own read: a forge failure there must not hide the
  // PR header, and the reverse lookup can lag without the page looking broken.
  useEffect(() => {
    void detailNonce;
    if (!ready) return;
    let cancelled = false;
    const by = getClient();
    frontApi()
      .prThreads(repo, number)
      .then((list) => {
        if (!cancelled) setLinks({ list, by });
      })
      .catch(() => {
        if (!cancelled) setLinks({ list: [], by });
      });
    return () => {
      cancelled = true;
    };
  }, [repo, number, detailNonce, ready]);

  useEffect(() => {
    void commentsNonce;
    if (!ready) return;
    let cancelled = false;
    const from = stamp();
    const belongs = landsPart("comments", from);
    setCommentsLoading(true);
    readPart("comments", api().comments(repo, number, accountId))
      .then((page) => {
        if (cancelled || !belongs()) return;
        setTalk({ value: page, read: from });
        setCommentsError(null);
        setCommentsLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled || !belongs()) return;
        if (mayNotRead(cause)) refusePart("comments");
        setCommentsError(errorMessage(cause));
        setCommentsLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, commentsNonce, ready, stamp, readPart, landsPart, refusePart]);

  useEffect(() => {
    void checksNonce;
    if (!ready) return;
    let cancelled = false;
    const generation = checksGeneration.current;
    const from = stamp();
    const belongs = landsPart("checks", from);
    const current = () => !cancelled && generation === checksGeneration.current && belongs();
    setChecksLoading(true);
    readPart("checks", api().checks(repo, number, accountId))
      .then((result) => {
        if (!current()) return;
        setRun({ value: result, read: { ...from, head: result.head_sha } });
        setChecksError(null);
        setChecksLoading(false);
      })
      .catch((cause: unknown) => {
        if (!current()) return;
        if (mayNotRead(cause)) refusePart("checks");
        else if (isOther(shownRun.current.read)) setRun(NOTHING);
        setChecksError(errorMessage(cause));
        setChecksLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [
    api,
    repo,
    number,
    accountId,
    checksNonce,
    ready,
    stamp,
    readPart,
    landsPart,
    refusePart,
    isOther,
  ]);

  /** Checks of another commit than the header's say nothing about it. */
  const otherChecks =
    fresh &&
    run.read !== null &&
    header.read !== null &&
    sameCommit(header.read.head, header.read.forgeHead ?? null) &&
    !sameCommit(run.read.head, header.read.head);

  /** Counts the reads of the changed files, so a page asked for before a refresh is dropped. */
  const diffRead = useRef(0);
  const shownDiff = useLatest(change);
  useEffect(() => {
    void codeKey;
    const of = codeNow.current;
    if (!ready || !of) return;
    // While the page shows an earlier commit than the forge has, a diff read now
    // would be the newer one's. The person asks for that with "Show them".
    if (of.forgeHead && of.head && !sameCommit(of.forgeHead, of.head)) return;
    const from = stamp(of);
    const asked = diffAsked.current;
    if (
      asked &&
      asked.nonce === diffNonce &&
      asked.of.round === from.round &&
      sameSource(asked.of, from) &&
      sameDiff(asked.of, from)
    ) {
      return;
    }
    const beside = shown.current === null ? detailRead.current : null;
    diffAsked.current = { nonce: diffNonce, of: from, beside };
    diffRead.current += 1;
    const read = diffRead.current;
    const belongs = landsPart("diff", from);
    const current = () => read === diffRead.current && belongs();
    // The pull request may have named the base commit meanwhile.
    const asOf = () => diffAsked.current?.of ?? from;
    // As many pages as are on screen, so a refresh leaves nobody at the top.
    const depth = shownDiff.current.value?.page.page ?? 1;
    // One computer for all of them, whichever is in front by the next one.
    const reader = api();
    setDiffReading(true);
    setDiffLoading(false);
    void (async () => {
      try {
        let files: ForgeFileDiff[] = [];
        let last: ForgeDiffPage | null = null;
        do {
          const next: ForgeDiffPage = await readPart(
            "diff",
            reader.getDiff(repo, number, (last?.page ?? 0) + 1, null, accountId),
          );
          if (!current()) return;
          files = last ? mergeDiffPages(files, next) : next.files;
          last = next;
        } while (last.has_more && last.page < depth);
        const page = last;
        const of = asOf();
        setChange((before) => ({
          value: { page, files: sameFiles(before.value?.files ?? NO_FILES, files) },
          read: of,
        }));
        setDiffError(null);
      } catch (cause) {
        if (!current()) return;
        // Files stay only while they are known to be this commit's: from another
        // one, another base or an earlier visit they would pass for it.
        const { read: had } = shownDiff.current;
        if (mayNotRead(cause)) {
          refusePart("diff");
        } else if (!had || !sameSource(had, from) || !sameDiff(had, asOf())) {
          setChange(NOTHING);
        } else {
          // They are, so what is decided over them does not wait for a Retry.
          setChange((before) =>
            before.read ? { ...before, read: { ...before.read, round: from.round } } : before,
          );
        }
        setDiffError(errorMessage(cause));
      }
      setDiffReading(false);
    })();
  }, [
    api,
    repo,
    number,
    accountId,
    diffNonce,
    ready,
    codeKey,
    stamp,
    readPart,
    landsPart,
    refusePart,
  ]);
  useEffect(
    () => () => {
      diffRead.current += 1;
      diffAsked.current = null;
    },
    [],
  );

  useEffect(() => {
    void commitsNonce;
    if (!ready) return;
    let cancelled = false;
    const from = stamp();
    const belongs = landsPart("commits", from);
    setCommitsLoading(true);
    readPart("commits", api().commits(repo, number, accountId))
      .then((commitList) => {
        if (cancelled || !belongs()) return;
        setHistory({ value: commitList, read: from });
        setCommitsError(null);
        setCommitsLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled || !belongs()) return;
        if (mayNotRead(cause)) refusePart("commits");
        setCommitsError(errorMessage(cause));
        setCommitsLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, repo, number, accountId, commitsNonce, ready, stamp, readPart, landsPart, refusePart]);

  // What the account can do depends on the head, the checks and the rules, so
  // it is read again after anything that may change it.
  useEffect(() => {
    void actionsNonce;
    void detailNonce;
    void offerKey;
    if (!canAct || !ready || !codeNow.current) return;
    let cancelled = false;
    const from = stamp(codeNow.current);
    let retry: ReturnType<typeof setTimeout> | undefined;
    api()
      .prActions(repo, number, accountId)
      .then((result) => {
        if (cancelled || !lands(from)) return;
        setOffer({ value: result, read: { ...from, head: result.head_sha, baseSha: null } });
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
        if (cancelled || !lands(from)) return;
        // It is in no kept copy. What the account could do is not what it can do now.
        if (mayNotRead(cause) || isOther(shownOffer.current.read)) setOffer(NOTHING);
        if (hasNoActions(cause)) setActionless(true);
        else setActionsError(errorMessage(cause));
      });
    return () => {
      cancelled = true;
      clearTimeout(retry);
    };
  }, [
    api,
    repo,
    number,
    accountId,
    canAct,
    actionsNonce,
    detailNonce,
    ready,
    offerKey,
    stamp,
    lands,
    isOther,
  ]);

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
    const show = (next: ForgeChecks, from: ReadStamp) => {
      if (!lands(from)) return;
      const known = shown.current?.read?.passed ?? [];
      if (known.some((head) => sameCommit(head, next.head_sha))) {
        // The computer says so again after the header was read: ask it once more.
        setDetailNonce((value) => value + 1);
      }
      checksGeneration.current += 1;
      setRun({ value: next, read: { ...from, head: next.head_sha } });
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
        show(event.checks, stamp());
        return;
      }
      const read = ++latestRead;
      const from = stamp();
      const belongs = landsPart("checks", from);
      readPart("checks", api().checks(repo, number, accountId))
        .then((next) => {
          if (!closed && read === latestRead && belongs()) show(next, from);
        })
        .catch((cause: unknown) => {
          // What is on screen stays after any other failure: its own request reports it.
          if (closed || read !== latestRead || !belongs() || !mayNotRead(cause)) return;
          refusePart("checks");
          setChecksError(errorMessage(cause));
          setChecksLoading(false);
        });
    });
    return () => {
      closed = true;
      stop?.();
    };
  }, [
    route.client,
    api,
    repo,
    number,
    accountId,
    ownUpdates,
    stamp,
    lands,
    readPart,
    landsPart,
    refusePart,
  ]);

  /** Reads what did not load, for a connection that is back. */
  const readMissing = useLatest(() => {
    // After a refusal nothing is there, and what was on its way landed nowhere.
    if (refused) {
      retryPage();
      return;
    }
    if (error !== null || inDoubt) setDetailNonce((value) => value + 1);
    if (commentsError !== null) setCommentsNonce((value) => value + 1);
    if (commitsError !== null) setCommitsNonce((value) => value + 1);
    if (diffError !== null) setDiffNonce((value) => value + 1);
    if (checksError !== null) setChecksNonce((value) => value + 1);
    if (actionsError !== null) setActionsNonce((value) => value + 1);
    if (discussion.error !== null) discussion.reload();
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
  const readFrom = useRef(route.client);
  useEffect(() => {
    if (!route.client || readFrom.current === route.client) return;
    const replaced = readFrom.current !== null;
    readFrom.current = route.client;
    if (replaced) readAll.current();
  }, [route.client]);

  // What another visit starts with: what this client and account read, and
  // nothing else. A state nobody could confirm is not kept.
  const agrees = change.read && header.read && sameDiff(change.read, header.read);
  useEffect(() => {
    const read = header.read;
    const by = live();
    if (!pr || !read || !sameSource(read, by) || route.client !== by.client) return;
    seen.current = pr.summary;
    if (inDoubt) {
      memory?.forgetDetail(place);
      return;
    }
    const mine = <T,>(part: Part<T>) =>
      part.read && sameSource(part.read, read) ? part.value : null;
    memory?.keepDetail(place, {
      pr,
      comments: posted(mine(talk)),
      checks: mine(run),
      commits: mine(history),
      diff: agrees ? mine(change) : null,
    });
  }, [
    header,
    pr,
    inDoubt,
    talk,
    run,
    history,
    change,
    agrees,
    memory,
    place,
    seen,
    live,
    route.client,
  ]);
  /** Ends an action. What was read before it says nothing about the pull request now. */
  const endAct = (outcome: PrOutcome) => {
    store.current?.forgetDetail(place);
    endPrWrite(place, "act", outcome);
  };

  // An answer is shown by the page that is open when it comes, which need not
  // be the one the write was sent from.
  const commentsReading = useLatest(commentsLoading);
  const [talkVersion, setTalkVersion] = useState(0);
  /** Changes the conversation on screen; what it was read with stays. */
  const sayHere = (edit: (page: ForgeCommentPage) => ForgeCommentPage) =>
    setTalk((now) => (now.value ? { ...now, value: edit(now.value) } : now));
  usePrOutcomes(place, ({ from, pr: after, comments: edit, read = [], doubt }, slot) => {
    // The answer belongs to what the write was sent with. For another client, or
    // after a refusal, it only says that there is something new to read.
    if (!from || !sameSource(from, live())) {
      if (doubt) setInDoubt(true);
      if (after || edit || doubt || read.length > 0) {
        setDetailNonce((value) => value + 1);
        setCommentsNonce((value) => value + 1);
      }
      return;
    }
    const now = shown.current;
    if (after && now?.value && now.read?.round === askedRound.current) {
      detailRead.current += 1;
      const { head_sha: head } = now.value.summary;
      setHeader({
        value: atHead(after, head),
        read: {
          ...now.read,
          base: after.summary.base_branch,
          baseSha: after.base_sha,
          forgeHead: after.summary.head_sha,
          partialReviews: after.summary.reviews_incomplete === true,
        },
      });
      setError(null);
      setInDoubt(false);
      setLoading(false);
      // What could be done with an open one says nothing about a closed one.
      if (after.summary.state !== now.value.summary.state) setOffer(NOTHING);
    } else if (after || read.includes("pr")) {
      setDetailNonce((value) => value + 1);
    }
    if (doubt) setInDoubt(true);
    if (edit) sayHere(edit);
    // A list asked for before the write may arrive without it.
    if (read.includes("comments") || (edit && commentsReading.current)) {
      setCommentsNonce((value) => value + 1);
    }
    // Several requests at the forge, and a comment changes nothing in them.
    if (slot === "act") setActionsNonce((value) => value + 1);
    // What was posted here can be edited once the discussion is read again.
    else if (edit) setTalkVersion((value) => value + 1);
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
      const theirs = !ours && shown.current?.value?.summary.state !== "merged";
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
  /** The commit, base and round on screen, for what is read about them elsewhere. */
  const about = JSON.stringify([
    header.read?.round ?? 0,
    pr?.summary.head_sha ?? "",
    pr?.summary.base_branch ?? "",
  ]);
  /**
   * A read beside the page's own ones ended: for a refused edit, or a guide. Refused,
   * it takes what is remembered along, whether or not this page is still there, and
   * the page on screen reads again and says for itself what may stay.
   */
  const readBeside = useCallback(
    (cause: unknown) => {
      const memory = store.current;
      if (memory && mayNotRead(cause)) memory.forgetLate(memory.era, accountId, repo);
    },
    [accountId, repo],
  );
  const discussionAccount = fresh && caps?.pull_request_review ? accountId : null;
  const discussion = usePrDiscussion({
    repo,
    number,
    accountId: discussionAccount,
    account: accountId,
    signal: `${about} ${pr?.summary.state ?? ""} ${commentsNonce} ${talkVersion}`,
    stamp,
    press: (what) => press(what),
    can: (what) => can(what),
    onWritten: onDiscussionWritten,
    onReadFailed: readBeside,
  });
  const draftReview = useDraftReview(prKey(repo, number), accountId);
  /**
   * Sends one action for the commit this page shows. The daemon refuses it
   * when the head has moved; the next read of the actions then says so.
   */
  const act = async (action: ForgePrAction) => {
    const go =
      action.type === "resolve_thread"
        ? press("resolve")
        : action.type === "merge"
          ? press("merge")
          : press("decide");
    const seenHead = go?.from.head;
    if (!go || !seenHead || !beginPrWrite(place, "act", actingName(action))) return;
    const words = action.type === "review" ? action.body : "";
    const settle = words === "" ? undefined : drafts.send(words);
    // Only these can leave the pull request merged, closed or open.
    const changesState = action.type !== "review" && action.type !== "resolve_thread";
    let outcome: PrOutcome = {};
    try {
      const { pr: after, notice } = await go.api.actOnPr(repo, number, seenHead, action, accountId);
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
      endAct({ ...outcome, from: go.from });
    }
  };

  const startOnPr = () => {
    const seenHead = press("start")?.from.head;
    if (!pr || !seenHead || !startIn) return;
    openNewThread({
      host: startIn.host,
      workspace: startIn.workspace,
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
    // The checks on screen now, not the ones there once an answer has come.
    const shown = run.value ? rerunAction(run.value) : null;
    if (shown?.kind !== "ready") return;
    const go = press("rerun");
    if (!go || !beginPrWrite(place, "rerun")) return;
    const generation = checksGeneration.current;
    const { from } = go;
    const belongs = landsPart("checks", from);
    try {
      const result = await go.api.rerunChecks(repo, number, accountId, shown.head);
      if (generation !== checksGeneration.current || !belongs()) return;
      setRun({ value: result, read: { ...from, head: result.head_sha } });
      pushToast({ title: t("toast.rerunStarted"), variant: "success" });
    } catch (cause) {
      if (generation !== checksGeneration.current) return;
      const refused = wasRefused(cause);
      pushToast({
        title: t(refused ? "toast.rerunFailed" : "toast.rerunUnknown"),
        description: errorMessage(cause),
        variant: "error",
      });
      if (!refused) setChecksNonce((value) => value + 1);
    } finally {
      endPrWrite(place, "rerun");
    }
  };

  /** The forge has other commits than the files on screen, so a page of the diff would be theirs. */
  const behind = () => {
    const { header: at, diff: files } = asIs.current.reads;
    return isBehind(asIs.current.reads, live()) || !at || !files || !sameDiff(files, at);
  };
  const loadMoreDiff = async () => {
    if (!diffPage?.has_more || diffLoading || diffReading || behind()) return;
    const read = diffRead.current;
    const of = change.read;
    const belongs = landsPart("diff", of ?? live());
    setDiffLoading(true);
    try {
      const next = await readPart(
        "diff",
        api().getDiff(repo, number, diffPage.page + 1, null, accountId),
      );
      if (read !== diffRead.current || !belongs()) return;
      if (behind()) {
        setDiffLoading(false);
        return;
      }
      setChange((before) =>
        before.value
          ? { ...before, value: { page: next, files: mergeDiffPages(before.value.files, next) } }
          : before,
      );
    } catch (cause) {
      if (read !== diffRead.current || !belongs()) return;
      if (mayNotRead(cause)) {
        // As when the first page is refused: the pages before it do not stay either.
        refusePart("diff");
        setDiffError(errorMessage(cause));
      } else {
        pushToast({
          title: t("toast.diffMoreFailed"),
          description: errorMessage(cause),
          variant: "error",
        });
      }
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
  // ---- What was typed and is not finished ----
  const filesHead = change.read?.head ?? null;
  const unfinished = useKeptLines(discussion.scope);
  const unfinishedByPath = useMemo(() => {
    const byPath = new Map<string, KeptLine[]>();
    for (const line of unfinished) {
      // Each belongs to the commit it was typed on, and to no other.
      if (!sameCommit(line.head, filesHead)) continue;
      byPath.set(line.path, [...(byPath.get(line.path) ?? []), line]);
    }
    return byPath;
  }, [unfinished, filesHead]);
  /** Where words that were typed belong now; what has no place is listed, not moved. */
  const placeOfText = (item: KeptText): KeptPlace => {
    const files = change.read || diffError ? diffFiles : null;
    const onScreen = (path: string, on: (row: PatchRow) => boolean): KeptPlace => {
      // Still being read: nothing is said to be gone.
      if (!files) return "here";
      if (!change.value) return "unread";
      const file = files.find((candidate) => candidate.path === path);
      if (!file) return diffPage?.has_more ? "later" : "gone";
      return rowsOf(file).some(on) ? "here" : "gone";
    };
    // The conversation did not load at all, so nothing typed in it has its box.
    const noTalk: KeptPlace = !comments && commentsError ? "unread" : "here";
    switch (item.kind) {
      case "line": {
        const { line } = item;
        if (files && filesHead && !sameCommit(line.head, filesHead)) return "gone";
        // A change to a drafted comment shows inside it, so it needs that, too.
        const inside = draftReview.review.comments.find(({ id }) => id === line.what);
        if (line.what !== NEW && !inside) return "gone";
        return onScreen(
          line.path,
          (row) => isOnRow(line, row) && (!inside || sitsOn(inside, row, filesHead)),
        );
      }
      case "drafted":
        // The review itself lists them, wherever one can be opened.
        return discussion.tools?.verdicts.length === 0
          ? onScreen(item.comment.path, (row) => sitsOn(item.comment, row, filesHead))
          : "here";
      case "reply":
        if (!talk.read) return noTalk;
        return comments?.threads.some(({ thread_id: id }) => id === item.thread) ? "here" : "gone";
      case "edit": {
        const id = item.subject.split(":").slice(1).join(":");
        const all = [
          ...(comments?.comments ?? []),
          ...(comments?.threads.flatMap((thread) => thread.comments) ?? []),
        ];
        if (id === "") return "here";
        if (!talk.read) return noTalk;
        return all.some((comment) => comment.comment_id === id) ? "here" : "gone";
      }
      case "comment":
        return noTalk;
      default:
        return "here";
    }
  };
  const keptTexts = (
    <KeptTexts
      account={accountId}
      repo={repo}
      number={number}
      placeOf={placeOfText}
      onOpenFile={(path) => openFile(path)}
    />
  );
  // ---- What may be done now. One question, asked of what was really read ----
  const frontNow = links?.by ?? null;
  const linked = linkedThreads?.some((link) => link.thread_id === agentThread?.thread_id) ?? false;
  const boundBy = linked ? frontNow : (readBy.get(agentThread?.workspace_path ?? "") ?? null);
  const by = (client: ReinClient | null): ReadStamp => ({
    ...source,
    client,
    round,
    head: null,
    base: null,
    baseSha: null,
  });
  const reads: PrReads = {
    header: header.read,
    ...(offer.value ? { actions: offer.read } : {}),
    ...(change.value ? { diff: change.read } : {}),
    ...(run.value ? { checks: run.read } : {}),
    ...(talk.value ? { comments: talk.read } : {}),
    ...(discussion.tools ? { tools: discussion.read } : {}),
    ...(agentThread ? { thread: by(boundBy) } : {}),
    // A project comes from the computer's own live list; a thread's folder is
    // one whose remotes were read.
    ...(startIn
      ? { folder: by(startIn.from === null ? getClient() : (readBy.get(startIn.from) ?? null)) }
      : {}),
  };
  // ---- Every held action comes back (ADR-298, docs/forges.md) ----
  useLayoutEffect(() => {
    for (const read of [header.read, offer.read, run.read, discussion.read]) {
      if (read?.head) heard.current.add(read.head);
      if (read?.forgeHead) heard.current.add(read.forgeHead);
    }
  }, [header.read, offer.read, run.read, discussion.read]);
  // Checks and review tools are how the page often hears of a push first. What
  // the account can do names it, too, but then the page already offers to show
  // it. The header is read once for each such commit, and then knows it.
  const pushed =
    fresh && header.read?.round === round ? unknownHead(reads, source, ["checks", "tools"]) : null;
  useEffect(() => {
    if (pushed === null || loading || error !== null) return;
    setDetailNonce((value) => value + 1);
  }, [pushed, loading, error]);
  // The header stood by its commit, so the part that names another is late. It
  // is asked again once; one that still says so holds only what needs it.
  const lateChecks =
    otherChecks && pushed === null ? `${run.read?.head} ${header.read?.head}` : null;
  const checksAsked = useRef<string | null>(null);
  useEffect(() => {
    if (lateChecks === null || checksLoading || checksAsked.current === lateChecks) return;
    checksAsked.current = lateChecks;
    setChecksNonce((value) => value + 1);
  }, [lateChecks, checksLoading]);
  const lateTools =
    fresh &&
    pushed === null &&
    discussion.read !== null &&
    header.read?.head &&
    sameCommit(header.read.head, header.read.forgeHead ?? null) &&
    !sameCommit(discussion.read.head, header.read.head)
      ? `${discussion.read.head} ${header.read.head}`
      : null;
  const toolsAsked = useRef<string | null>(null);
  const { reading: toolsReading, reload: readTools } = discussion;
  useEffect(() => {
    if (lateTools === null || toolsReading || toolsAsked.current === lateTools) return;
    toolsAsked.current = lateTools;
    readTools();
  }, [lateTools, toolsReading, readTools]);
  /** For drawing: the page as it is on screen. */
  const can = (what: PrAct) =>
    mayAct(what, reads, { ...source, front: getClient(), round, doubt: inDoubt });
  /** For sending: the same question, about this very moment. */
  const asIs = useLatest({ reads, round, inDoubt });
  const may = (what: PrAct) =>
    mayAct(what, asIs.current.reads, {
      ...live(),
      front: getClient(),
      round: asIs.current.round,
      doubt: asIs.current.inDoubt,
    });
  /**
   * Asked when something is sent. It is the only way to a write: it refuses, or
   * hands out the client and what was read as they are at this moment.
   */
  const press = (what: PrAct): Press | null => {
    const at = asIs.current.reads.header;
    if (!at || !may(what)) return null;
    return {
      api: what === "hand" || what === "handConversation" ? frontApi() : api(),
      from: { ...at, ...live(), round: asIs.current.round },
    };
  };
  const revision = pr ? prRevision(pr.summary) : "";
  const viewed = useViewedFiles(prKey(repo, number), revision);
  const jumpToFile = useDiffJump({
    active: tab === "files" && (diffError === null || change.value !== null),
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
    const body = drafts.read(id);
    const go = body.trim() ? press("reply") : null;
    if (!go || !beginPrWrite(place, `reply:${id}`)) return;
    const temporaryId = `tmp_${Date.now()}`;
    const inThread =
      (change: (items: ForgeReviewThread["comments"]) => ForgeReviewThread["comments"]) =>
      (page: ForgeCommentPage): ForgeCommentPage => ({
        ...page,
        threads: page.threads.map((item) =>
          item.thread_id === id ? { ...item, comments: change(item.comments) } : item,
        ),
      });
    const added = inThread((items) => [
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
    sayHere(added);
    const settle = drafts.send(body, id);
    let outcome: PrOutcome = {};
    try {
      const comment = await go.api.reply(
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
        ...(wasRefused(cause) ? {} : { read: ["comments"] }),
      };
      pushToast({
        title: t(wasRefused(cause) ? "toast.replyFailed" : "toast.replyUnknown"),
        description: errorMessage(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, `reply:${id}`, { ...outcome, from: go.from });
    }
  };

  const submitComment = async () => {
    const body = commentDraft;
    const go = body.trim() && acting === null ? press("comment") : null;
    if (!go || !beginPrWrite(place, "comment")) return;
    const temporaryId = `tmp_${Date.now()}`;
    const optimistic: ForgeComment = {
      comment_id: temporaryId,
      author: t("conversation.you"),
      body,
      created_at: new Date().toISOString(),
      updated_at: null,
      web_url: null,
    };
    sayHere((page) => ({ ...page, comments: appendComment(page.comments, optimistic) }));
    const settle = drafts.send(body);
    let outcome: PrOutcome = {};
    try {
      const comment = await go.api.comment(repo, number, body, accountId);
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
        ...(wasRefused(cause) ? {} : { read: ["comments"] }),
      };
      pushToast({
        title: t(wasRefused(cause) ? "toast.commentFailed" : "toast.commentUnknown"),
        description: errorMessage(cause),
        variant: "error",
      });
    } finally {
      endPrWrite(place, "comment", { ...outcome, from: go.from });
    }
  };

  const hold = usePress();
  /**
   * A press on either button is also about who gets it: the thread linked to the
   * pull request can take the place of the one on its branch at any moment.
   */
  const handing = (thread: ForgeReviewThread | null) =>
    hold.button(JSON.stringify([agentThread?.host, agentThread?.thread_id, thread?.thread_id]), {
      onClick: () => void handToAgent(thread),
    });
  const handToAgent = async (thread: ForgeReviewThread | null) => {
    if (!agentThread) {
      pushToast({
        title: t("toast.openThreadFirst"),
        description: t("toast.openThreadFirstBody"),
        variant: "error",
      });
      return;
    }
    const go = thread ? press("handConversation") : press("hand");
    if (!go) return;
    if (!beginPrWrite(place, "hand", thread?.thread_id ?? "general")) return;
    const openThis = (threadId: string) => ({
      label: t("toast.openThread"),
      onClick: () => openThread(stableThreadId(threadId, machine)),
    });
    try {
      const result = await go.api.handToAgent(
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
      const action = openThis(result.thread_id);
      pushToast({
        title: t("toast.handed", { number, title: agentThread.title }),
        description: t("toast.handedBody"),
        variant: "success",
        ...(here ? {} : { action }),
      });
      if (here) action.onClick();
    } catch (cause) {
      if (wasRefused(cause)) {
        pushToast({
          title: t("toast.handFailed"),
          description: errorMessage(cause),
          variant: "error",
        });
        return;
      }
      // The agent may be at work on it: a second one would start the same again.
      pushToast({
        title: t("toast.handUnknown"),
        description: joinSentences([
          cause instanceof WriteUnconfirmedError ? null : errorMessage(cause),
          t("toast.handUnknownBody"),
        ]),
        variant: "error",
        action: openThis(agentThread.thread_id),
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
  const talkCount = comments
    ? comments.comments.length + comments.threads.filter((thread) => !thread.resolved).length
    : null;
  /** The person was told of newer commits, and the page shows the ones before. */
  const forgeMoved =
    fresh &&
    header.read?.round === round &&
    !!header.read.forgeHead &&
    !!header.read.head &&
    !sameCommit(header.read.forgeHead, header.read.head);
  const moved =
    forgeMoved ||
    (fresh &&
      offer.read !== null &&
      header.read?.round === round &&
      offer.read.round === round &&
      sameSource(offer.read, source) &&
      !sameCommit(offer.read.head, header.read.head));
  // What the account may do with the state on screen. Whether it can be done
  // now is `can`'s to say: the buttons stay, and wait.
  const offered = panel && fresh && !moved && !inDoubt ? actions : null;
  const reasonWords = { forge: forgeLabel(repo.forge), base: summary?.base_branch ?? "" };
  const resolveBlock = offered ? blockReason(offered.resolve_threads.block, reasonWords) : null;
  const startBlock = offered
    ? (blockReason(offered.start.block, reasonWords) ??
      handoffNeeds ??
      (startIn ? null : t("start.needsProject")))
    : null;
  const deciding = can("decide");
  /**
   * The forge did not give all the reviews: no verdict stands, and what merges
   * waits for them while the rest goes on. A row alone does not say so.
   */
  const partial =
    pr?.summary.reviews_incomplete === true ||
    (deciding && !can("merge")) ||
    (can("lifecycle") && !can("mergeFromHeader"))
      ? { reading: loading, retry: () => setDetailNonce((value) => value + 1) }
      : null;
  /** The lines on screen are of the commit in the header. */
  const lines = can("lines");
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
            about={about}
            held={!can("stack")}
            partialReviews={partial !== null}
            press={(action) => (action === "merge" ? press("mergeFromHeader") : press("stack"))}
            onOpenPr={onOpenPr}
            onChanged={() => refreshInPlace(true)}
          />
        ) : null}
        {fresh && pr && account && caps?.pull_request_actions ? (
          <PrActions
            summary={pr.summary}
            accountId={account.account_id}
            signal={`${pr.summary.updated_at} ${pr.summary.state} ${checks?.state ?? ""}`}
            about={about}
            {...(panel ? { elsewhere: PANEL_ACTIONS } : {})}
            held={acting !== null || !can("lifecycle")}
            partialReviews={partial !== null}
            press={(action) => {
              const go = NEEDS_REVIEWS.has(action) ? press("mergeFromHeader") : press("lifecycle");
              if (!go || !beginPrWrite(place, "act", action)) return null;
              lifecycleFrom.current = go.from;
              return go;
            }}
            end={(action, cause) =>
              endAct({
                ...(lifecycleFrom.current ? { from: lifecycleFrom.current } : {}),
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
        {/* The side column says it, unless it has nothing to say or could not be read. */}
        {forgeMoved && (!panel || summary?.state === "merged" || actionsError !== null) ? (
          <p className="q-pr-stale" role="status">
            {t("actions.moved")}{" "}
            <button type="button" className="q-link" onClick={retryPage}>
              {t("actions.reload")}
            </button>
          </p>
        ) : null}
        {failed ? (
          <EmptyState
            fill
            tone="error"
            icon={CircleAlertIcon}
            title={t("detail.failed")}
            description={error}
            action={
              <>
                <button type="button" className="q-btn secondary" onClick={onBack}>
                  {t("detail.back")}
                </button>
                <ActButton className="q-btn secondary" busy={loading} onClick={retryPage}>
                  {t("common:retry")}
                </ActButton>
              </>
            }
          >
            {/* The words only, and nothing of where they were typed. */}
            <KeptTexts account={accountId} repo={repo} number={number} />
          </EmptyState>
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
                  <Count value={talkCount} />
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
                                disabled={
                                  !can("reply") || drafts.read(thread.thread_id).trim() === ""
                                }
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
                                !can("resolve") ||
                                acting !== null ||
                                !offered.resolve_threads.available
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
                            disabled={!can("handConversation") || handBusy || handoffNeeds !== null}
                            title={
                              handoffNeeds ??
                              (agentThread
                                ? t("conversation.sendTo", { title: agentThread.title })
                                : agentThreads.length > 0
                                  ? t("side.chooseThread")
                                  : t("conversation.needsThread"))
                            }
                            {...handing(thread)}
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
                    {/* There from the start, so nothing below it moves. What was typed is the
                        person's own; nothing is sent from what an earlier visit read. */}
                    <div className="mt-4">
                      <div className="q-composer">
                        <textarea
                          aria-label={t("conversation.commentOn", { number })}
                          placeholder={t("conversation.commentOn", { number })}
                          // Words belong to an account, and none is known yet.
                          readOnly={!ready}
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
                              disabled={commentBusy || !deciding}
                              head={summary?.head_sha ?? null}
                              body={trimMessage(commentDraft)}
                              why={reviewWhy}
                              onAct={(action) => void act(action)}
                            />
                          ) : null}
                          <ActButton
                            className="q-btn primary"
                            busy={commentBusy}
                            disabled={
                              !can("comment") || commentDraft.trim() === "" || acting !== null
                            }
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
                  </>
                )}
                {keptTexts}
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
                  held={!lines}
                  thread={agentThread}
                  onJump={openFile}
                  onReadFailed={readBeside}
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
                      held={!can("rerun")}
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
              <div aria-busy={(change.value !== null && diffReading) || undefined}>
                {keptTexts}
                {!change.value && diffError ? (
                  <TabError
                    title={t("files.failed")}
                    message={diffError}
                    busy={diffReading}
                    onRetry={() => setDiffNonce((value) => value + 1)}
                  />
                ) : !change.value ? (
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
                        held={!can("review")}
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
                        held={!lines}
                        onSet={viewed.set}
                        onOpen={viewed.setOpen}
                        drafted={draftsByPath.get(file.path) ?? NO_COMMENTS}
                        draft={draftReview.lines}
                        scope={discussion.scope}
                        unfinished={unfinishedByPath.get(file.path) ?? NO_LINES}
                        head={filesHead}
                        writable={(discussion.tools?.verdicts.length ?? 0) > 0}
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
                    checks={run.read && !otherChecks ? checks : null}
                    error={actionsError}
                    settling={!deciding}
                    reviews={partial}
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
                  held={!can("rerun")}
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
                partial ? null : (
                  <p className="q-faint" style={{ fontSize: 12, margin: "4px 0" }}>
                    {t("side.noReviews")}
                  </p>
                )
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
              {partial ? <PartialReviews words="unknown" {...partial} /> : null}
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
                  held={!can("review")}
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
                  disabled={!can("hand") || handBusy || handoffNeeds !== null}
                  {...handing(null)}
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
                      disabled={!can("start") || startBlock !== null}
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
