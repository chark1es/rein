import "@/styles/viewParts.css";

import { toProtoError } from "@/lib/client/errors";
import "./issues.css";
import {
  CircleDotIcon,
  ExternalLinkIcon,
  FolderIcon,
  LinkIcon,
  MessageSquareIcon,
  PlusIcon,
  SearchIcon,
  UnlinkIcon,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { PhoneBackButton, PhoneLargeTitle } from "@/components/shell/PhoneNav";
import { ForgeMarkdown } from "@/components/thread/ForgeMarkdown";
import {
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuFooter,
  MenuGroup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "@/components/ui/menu";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { LoadingState, Skeleton, SkeletonText } from "@/components/ui/skeleton";
import { draftPlace, useCommentDrafts } from "@/features/forge/commentDrafts";
import { eachLimited, REMOTE_READS } from "@/features/forge/eachLimited";
import { mayNotRead } from "@/features/forge/pageMemory";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
import { accountsForRepo, forgeLabel } from "@/features/forge/store";
import { useVisit } from "@/features/forge/visit";
import { wasRefused } from "@/features/forge/writeOnce";
import { useProjects } from "@/features/projects/store";
import type {
  ForgeAccount,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeIssue,
  ForgeIssueCapabilities,
  ForgeIssueComment,
  ForgeIssueFilter,
  ForgeIssueState,
  ForgeIssueUpdate,
  ForgeRepoRef,
  HostId,
  LinearAccount,
  LinearIssue,
  LinearProjectTeam,
  Project,
  SavedIssueFilter,
  ThreadIssue,
} from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { usePress } from "@/hooks/use-press";
import type { ReinClient } from "@/lib/client/client";
import { formatList, formatNumber, i18n } from "@/lib/i18n";
import { useBackLayer } from "@/lib/platform/backStack";
import { goUp } from "@/lib/platform/goBack";
import { changeKey, readKey, recordIn, textsIn } from "@/lib/sharedKey";
import type { FormDraft } from "@/lib/sideDrafts";
import {
  currentConnectionReady,
  getClient,
  getState,
  onClientChange,
  pushToast,
  useApp,
} from "@/lib/store/appStore";
import { frontThreadId } from "@/lib/store/machines";
import { joined, useCommentPages } from "./commentPages";
import {
  type IssueField,
  type IssueSave,
  type IssueText,
  UnsavedEdits,
  useIssueEdits,
} from "./issueEdits";
import { JiraIssueDetail } from "./JiraIssueDetail";
import { type JiraOverview, jiraBindingLabel, jiraIssueRow } from "./jira";
import { type IssueTarget, NewIssueDialog } from "./NewIssueDialog";
import {
  type Group,
  type IssuesMemory,
  isFrom,
  issuesMemory,
  REMEMBERED,
  type Source,
  type TrackerAccess,
} from "./pageMemory";
import { type IssuePress, issueApis, useIssuePress } from "./press";
import { SavedFilters } from "./SavedFilters";
import {
  forgeIssueRow,
  groupLabel,
  ISSUE_FILTERS,
  type IssueApi,
  type IssueRow,
  issueCapabilitiesFor,
  issueError,
  issueKey,
  issueStateLabel,
  linearIssueRow,
  linearStateIsClosed,
  linearTeamLabel,
  relativeIssueAge,
  trackerKey,
} from "./store";
import { notifyThreadIssueLinks } from "./threadLinks";
import { useIssueReading } from "./useIssueReading";
import { useReadAgain, useTrackerReads } from "./useTrackerReads";

const HIDDEN_PROJECTS = "rein:issues:hidden-projects";
const PROJECT_ACCOUNTS = "rein:issues:project-accounts";

const readHidden = () => new Set(textsIn(readKey(HIDDEN_PROJECTS) ?? null));

const readProjectAccounts = () =>
  recordIn(readKey(PROJECT_ACCOUNTS) ?? null) as Record<string, string>;

/**
 * The computer read another account or project than the page asked about: the
 * project was mapped anew, on another device. Rows under the old account's name
 * would open its own issue of the same number.
 */
class MovedListing extends Error {
  /** The computer refused to go on from the page before: only a new first page can. */
  constructor(readonly isStale = false) {
    super();
  }
}

/** One page of a tracker that belongs to a project's own choice, not its remote. */
async function readChosen(
  apis: IssuePress,
  source: Exclude<Source, { kind: "forge" }>,
  filter: ForgeIssueFilter,
  query: string | null,
): Promise<{ rows: IssueRow[]; nextCursor: string | null }> {
  // An older daemon does not say where it read: its rows are taken, as before.
  const check = (from: { account: string; at: string } | null, at: string) => {
    if (from && (from.account !== source.accountId || from.at !== at)) throw new MovedListing();
  };
  // A place in a list is refused in any other list: that of another account or
  // project, and that of an older daemon.
  const refused = (cause: unknown): never => {
    const isStale = source.cursor !== null && toProtoError(cause).code === "conflict";
    throw isStale ? new MovedListing(true) : cause;
  };
  if (source.kind === "jira") {
    const page = await apis.jira
      .list(source.projectId, filter, source.cursor, query)
      .catch(refused);
    check(
      page.from && { account: page.from.account_id, at: page.from.jira_project_id },
      source.jiraProjectId,
    );
    return { ...page, rows: page.issues.map((issue) => jiraIssueRow(source.accountId, issue)) };
  }
  const page = await apis.issues
    .listLinearIssues(source.projectId, filter, source.cursor, query)
    .catch(refused);
  check(page.from && { account: page.from.account_id, at: page.from.team_id }, source.teamId);
  return { ...page, rows: page.issues.map((issue) => linearIssueRow(source.accountId, issue)) };
}

/** The page of a source after those already read. */
async function readNextPage(
  apis: IssuePress,
  source: Source,
  filter: ForgeIssueFilter,
  query: string | null,
): Promise<{ source: Source; rows: IssueRow[] }> {
  const page = source.page + 1;
  if (source.kind === "forge") {
    const result = await apis.issues.listForgeIssues(
      source.accountId,
      source.repo,
      filter,
      page,
      query,
    );
    return {
      source: { ...source, page, hasMore: result.hasMore },
      rows: result.issues.map((issue) => forgeIssueRow(source.accountId, issue)),
    };
  }
  const result = await readChosen(apis, source, filter, query);
  return {
    source: { ...source, page, cursor: result.nextCursor, hasMore: result.nextCursor !== null },
    rows: result.rows,
  };
}

/** `cause`: why the reading stopped, for what follows from it besides the words. */
type Pages = { source: Source; rows: IssueRow[]; error: string | null; cause?: unknown };

/** Whether the pages read before go along with the one that failed. */
const isGone = (cause: unknown): boolean => cause instanceof MovedListing || mayNotRead(cause);

const pageError = (cause: unknown): string =>
  cause instanceof MovedListing ? i18n.t("issues:movedListing") : issueError(cause);

/** Whether pages up to `depth` are still to be read. One that failed is Load more's. */
function shallow({ source, error }: Pages, depth: number): boolean {
  return error === null && (source.page === 0 || (source.hasMore && source.page < depth));
}

/**
 * A source read on to as many pages as `depth` says by then. A page that
 * fails leaves those before it, and Load more tries it again. Every page is
 * asked of the computer the first one was; `superseded` stops the reading.
 */
async function readPages(
  apis: IssuePress,
  from: Pages,
  depth: (source: Source) => number,
  filter: ForgeIssueFilter,
  query: string | null,
  superseded: () => boolean,
): Promise<Pages> {
  let { source, rows } = from;
  try {
    while (shallow({ ...from, source }, depth(source)) && !superseded()) {
      const next = await readNextPage(apis, source, filter, query);
      source = next.source;
      rows = mergeRows(rows, next.rows);
    }
  } catch (cause) {
    const error = pageError(cause);
    // Access is gone, or the pages are another listing's: so are those before it.
    if (isGone(cause)) return { source: { ...source, hasMore: false }, rows: [], error, cause };
    return { source, rows, error, cause };
  }
  return { ...from, source, rows };
}

function sortRows(rows: IssueRow[]): IssueRow[] {
  return [...rows].sort(
    (a, b) => new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime(),
  );
}

function mergeRows(existing: IssueRow[], incoming: IssueRow[]): IssueRow[] {
  const seen = new Set(existing.map((row) => row.key));
  return sortRows([...existing, ...incoming.filter((row) => !seen.has(row.key))]);
}

/** Whether two project lists name the same folders, so nothing is detected again. */
function sameProjects(a: Project[], b: Project[]): boolean {
  return (
    a.length === b.length &&
    a.every((project, index) => {
      const other = b[index];
      return (
        other !== undefined &&
        project.id === other.id &&
        project.path === other.path &&
        project.name === other.name
      );
    })
  );
}

/** The groups without those rows; one that had no others goes. */
function withoutRows(groups: Group[], isGone: (row: IssueRow) => boolean): Group[] {
  return groups.flatMap((group) => {
    const rows = group.rows.filter((row) => !isGone(row));
    if (rows.length === group.rows.length) return [group];
    return rows.length > 0 ? [{ ...group, rows }] : [];
  });
}

/** Whether `row` is one that `source` lists. */
const isListed = (source: Source, row: IssueRow): boolean =>
  row.accountId === source.accountId && isFrom(source, row.scope);

/** The account a project reads its repository with: the one picked for it, else the first. */
function accountOf(
  project: Project,
  repo: ForgeRepoRef,
  accounts: ForgeAccount[],
  choices: Record<string, string>,
): ForgeAccount | undefined {
  const candidates = accountsForRepo(accounts, repo);
  return (
    candidates.find((candidate) => candidate.account_id === choices[project.id]) ?? candidates[0]
  );
}

/** Whether the page still reads with the account of `row` where it is from. */
const isRead = (readers: readonly Source[], row: IssueRow): boolean =>
  readers.some((source) => isListed(source, row));

/** Whether the page reads where `row` is from, and with another account only. */
const isReplaced = (readers: readonly Source[], row: IssueRow): boolean =>
  !isRead(readers, row) && readers.some((source) => isFrom(source, row.scope));

const NO_LINKS: ReadonlySet<string> = new Set();

/** Whether a filter means the same thing to every tracker currently shown. */
function filterSupported(groups: Group[], filter: ForgeIssueFilter): boolean {
  if (filter === "open" || filter === "closed" || filter === "all") return true;
  if (groups.length === 0) return true;
  return groups.every((group) => {
    switch (filter) {
      case "assigned":
        return group.capabilities.assigned_filter;
      case "created":
        return group.capabilities.created_filter;
      case "mentioning":
        return group.capabilities.mentioning_filter;
      default:
        return true;
    }
  });
}

/**
 * Issues from every project's tracker, grouped by account.
 *
 * Every row comes from the daemon's tracker read. A failed read is shown in
 * its group and never replaced by remembered rows. A tracker the daemon says
 * it cannot read is not queried, and filters or actions it cannot honour are
 * not offered.
 *
 * Rows stay on screen while the connection drops. One the transport resumes
 * reads nothing; after a full reconnect they are marked as refreshing until
 * what replaces them has arrived.
 */
export function IssuesPage() {
  // Accounts, projects and issues are one computer's: another one starts afresh.
  // So does a new client: a sign-in or a pairing may reach another daemon under
  // the same name.
  const client = useSyncExternalStore(onClientChange, getClient, getClient);
  const { owner, key } = useVisit(client, true);
  return <ComputerIssues key={key} client={client} memory={issuesMemory(client, owner)} />;
}

/** Whether the page is still where the app is: only its layout goes away, not the visit. */
function onThisPage(): boolean {
  const { route } = getState().ui;
  return route.kind === "placeholder" && route.surface === "issues";
}

function ComputerIssues({ client, memory: current }: { client: ReinClient; memory: IssuesMemory }) {
  // One mount is one computer's: a host that becomes known changes nothing.
  const [memory] = useState(current);
  // Everything is read through the client the page was opened with: accounts
  // and cursors mean nothing to another, which can be in front before this
  // page is gone.
  const [apis] = useState(() => issueApis(client));
  const { t } = useTranslation(["issues", "common", "shell", "sidebar"]);
  const isPhone = useIsPhone();
  // Every handshake reads the projects again; the same list is no change.
  const listedProjects = useProjects((state) => state.projects);
  const [projects, setProjects] = useState(listedProjects);
  if (projects !== listedProjects && !sameProjects(projects, listedProjects)) {
    setProjects(listedProjects);
  }
  const projectsLoaded = useProjects((state) => state.loaded);
  // Issue links are the front daemon's: another computer's selected row
  // (a merged-list id, ADR-134) has none here.
  const selectedThreadId = useApp((state) => frontThreadId(state.ui.selectedThreadId));
  const connection = useApp((state) => state.connection.status);
  // Whose issues these are. A client that was just replaced leaves the last
  // computer's host in the store until its own handshake, so what is typed is
  // never kept under that one.
  const host =
    useApp((state) => (currentConnectionReady() === null ? null : state.localHostId)) ?? null;

  const [accounts, setAccounts] = useState<ForgeAccount[]>(memory.access.accounts);
  // The read the accounts are from; 0 until one answered.
  const [accountsSession, setAccountsSession] = useState(0);
  const accountsReady = accountsSession > 0;
  const accountsAt = useLatest(accountsSession);
  // Whether the forge account list actually arrived. A failed load must not
  // turn into "no account matches this repository": that note is only true
  // when the list was read.
  const [forgeAccountsKnown, setForgeAccountsKnown] = useState(false);
  const [accountsError, setAccountsError] = useState<string | null>(null);
  const [forgeCapabilities, setForgeCapabilities] = useState<ForgeCapabilityEntry[]>(
    memory.access.forge,
  );
  // Linear is not a forge, so its capabilities come in their own field.
  const [linearCapabilities, setLinearCapabilities] = useState<ForgeCapabilities | null>(
    memory.access.linear,
  );
  const [linearAccounts, setLinearAccounts] = useState<LinearAccount[]>(
    memory.access.linearAccounts,
  );
  const [mappings, setMappings] = useState<LinearProjectTeam[]>(memory.access.mappings);
  // Null when the daemon does not know Jira.
  const [jira, setJira] = useState<JiraOverview | null>(memory.access.jira);
  // The forge remotes found, with the project list and the read they are for.
  const [detected, setDetected] = useState<{
    projects: Project[];
    session: number;
    repos: Record<string, ForgeRepoRef>;
  } | null>(null);
  const repos = detected?.repos ?? memory.repos;
  const [hidden, setHidden] = useState<Set<string>>(() => readHidden());
  const [accountChoices, setAccountChoices] = useState<Record<string, string>>(() =>
    readProjectAccounts(),
  );
  const [filter, setFilter] = useState<ForgeIssueFilter>(memory.filter);
  const [searchInput, setSearchInput] = useState(memory.search);
  const [search, setSearch] = useState(memory.search);
  // Null until a daemon that keeps filters answered, so an older one shows
  // no menu it could not serve.
  const [savedFilters, setSavedFilters] = useState<SavedIssueFilter[] | null>(memory.savedFilters);
  const [creating, setCreating] = useState(false);
  // Rows of the last visit are there at once, and read again behind it.
  const [groups, setGroups] = useState<Group[]>(memory.groups);
  // The read the groups are from; 0 until every tracker was read once.
  const [landed, setLanded] = useState(memory.groups.length > 0 ? REMEMBERED : 0);
  // The read that last put rows on screen, which may be only part of one:
  // Linear and Jira land before the git remotes are known.
  const [rowsSession, setRowsSession] = useState(0);
  const { session, lost, interrupted } = useTrackerReads(connection, groups.length > 0);
  // The rows on screen are from a connection that ended, and what replaces
  // them has not arrived.
  const outdated = groups.length > 0 && (lost || rowsSession !== session);
  // An empty project list only means "no remotes to find" once it has been
  // read (or can never be read, offline). An unread list must not count as
  // settled, or the page commits "No issues to show" for a frame on a cold load.
  const projectsSettled = projectsLoaded || connection === "offline";
  // Whether forge remotes were detected for the current project list. Until
  // then the list shows its skeleton, not "No issues to show".
  const reposReady =
    projects.length === 0
      ? projectsSettled
      : detected?.projects === projects && detected.session === session;
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // The chosen row keeps the capabilities it was opened with, so an issue
  // that a filter change or a close removes from the list keeps its comment
  // and edit actions.
  const [selected, setSelected] = useState<{
    row: IssueRow;
    capabilities: ForgeIssueCapabilities;
  } | null>(memory.open);
  // Where the projects on the page read issues now, and with which account.
  const readers = useMemo(
    () =>
      projects
        .filter((project) => !hidden.has(project.id))
        .flatMap((project): Source[] => {
          const at = { projectId: project.id, page: 0, cursor: null, hasMore: false };
          const repo = repos[project.id];
          const account = repo && accountOf(project, repo, accounts, accountChoices);
          const mapping = mappings.find((each) => each.project_id === project.id);
          const binding = jira?.bindings.find((each) => each.project_id === project.id);
          return [
            ...(repo && account
              ? [
                  {
                    kind: "forge" as const,
                    accountId: account.account_id,
                    repo,
                    page: 0,
                    hasMore: false,
                  },
                ]
              : []),
            ...(mapping
              ? [
                  {
                    ...at,
                    kind: "linear" as const,
                    accountId: mapping.account_id,
                    teamId: mapping.team_id,
                  },
                ]
              : []),
            ...(binding
              ? [
                  {
                    ...at,
                    kind: "jira" as const,
                    accountId: binding.account_id,
                    jiraProjectId: binding.project.id,
                  },
                ]
              : []),
          ];
        }),
    [projects, hidden, repos, accounts, accountChoices, mappings, jira],
  );
  const readersNow = useLatest(readers);
  // Whatever put them there, nothing of an account that another one took the place of
  // is drawn: it would be changed as that account.
  const hasReplaced = useMemo(
    () => groups.some(({ rows }) => rows.some((row) => isReplaced(readers, row))),
    [groups, readers],
  );
  if (hasReplaced) setGroups(withoutRows(groups, (row) => isReplaced(readers, row)));
  if (selected && isReplaced(readers, selected.row)) setSelected(null);
  // An issue whose project is hidden or gone stays, and is only there to be read.
  const isHeld = !accountsReady || (selected !== null && !isRead(readers, selected.row));
  // A phone shows the list or the issue, one screen at a time. Both stay
  // mounted, so going back keeps the list's place and a comment draft.
  const [reading, setReading] = useState(memory.open?.reading ?? false);
  const onIssue = isPhone && reading && selected !== null;
  useBackLayer(onIssue, () => setReading(false));
  // The links read last, with the thread they are for: another thread's say
  // nothing about the selected one.
  const [links, setLinks] = useState<{ threadId: string; keys: ReadonlySet<string> } | null>(null);
  const linked = links !== null && links.threadId === selectedThreadId ? links.keys : NO_LINKS;
  const [refresh, setRefresh] = useState(0);
  // A link is this computer's own record: no tracker is read again for one.
  const [linkReads, setLinkReads] = useState(0);
  // Bumped whenever the query changes, so a page that arrives late for a
  // superseded search or filter is discarded instead of spliced in.
  const queryToken = useRef(0);
  // Counts the reads that landed. A refresh of the same query replaces the
  // rows too, and a page that followed on from the earlier ones may hold an
  // issue that left the list since.
  const listings = useRef(0);
  // The generation the rendered groups belong to, in state so the Load more
  // buttons disable as soon as a listing is superseded.
  const [generation, setGeneration] = useState(0);
  // The set of sources the current pages were read from. A page that arrives
  // after a project was hidden or an account changed belongs to a listing that
  // no longer exists and is dropped.
  const sourceSignature = useRef<string | null>(null);
  // The Linear-only listing read while git remotes were still being detected.
  // When detection finishes, forge groups are added beside it: its rows,
  // cursors and generation stay, so a Linear "Load more" is not undone.
  const linearOnly = useRef<{ key: string; token: number; landed: boolean } | null>(null);
  // The read the listing last started for, and what it finds on screen then.
  const listingSession = useRef(0);
  const shown = useLatest({ groups, landed });

  // A read can end when this page is left and the next one is there.
  const onScreen = useRef(false);
  useEffect(() => {
    onScreen.current = true;
    const hear = (source: Source | null) => {
      const isGone = (row: IssueRow) => source === null || isListed(source, row);
      setGroups((current) => withoutRows(current, isGone));
      setSelected((now) => (now && isGone(now.row) ? null : now));
      // What was asked for before that is dropped, and this page hears for itself.
      setRefresh((value) => value + 1);
    };
    memory.onLateSource.add(hear);
    return () => {
      onScreen.current = false;
      memory.onLateSource.delete(hear);
    };
  }, [memory]);

  // Another window chose an account: this page goes on with it, as the next visit would.
  useEffect(() => {
    const hear = ({ key }: StorageEvent) => {
      if (key === PROJECT_ACCOUNTS) setAccountChoices(readProjectAccounts());
    };
    window.addEventListener("storage", hear);
    return () => window.removeEventListener("storage", hear);
  }, []);

  // Choosing the filter or search already applied is not a new query: it
  // must leave the list alone instead of blanking it with no effect to rerun.
  const applyQuery = (next: ForgeIssueFilter, term: string) => {
    if (next === filter && term === search) return;
    queryToken.current += 1;
    setGeneration(queryToken.current);
    setGroups([]);
    setFilter(next);
    setSearch(term);
  };
  const changeFilter = (next: ForgeIssueFilter) => applyQuery(next, search);
  const runSearch = (term: string) => applyQuery(filter, term);

  // A cold deep link mounts before the socket handshake finishes.
  useEffect(() => {
    if (session === 0) return;
    let cancelled = false;
    setAccountsError(null);
    // Each discovery can fail on its own: a Linear sign-in that expired must
    // not hide the forge accounts that did load, and vice versa.
    Promise.allSettled([
      apis.issues.forgeAccounts(),
      apis.issues.linearAccounts(),
      apis.issues.projectTeams(),
      apis.jira.overview(),
    ]).then(([forge, linear, teams, jiraRead]) => {
      // This device may not read the accounts any more, so neither what they read.
      if (forge.status === "rejected" && mayNotRead(forge.reason)) {
        memory.forgetRead();
        if (!onScreen.current) for (const tell of [...memory.onLateSource]) tell(null);
      }
      if (cancelled) return;
      const failed = [forge, linear, teams, jiraRead].some((read) => read.status === "rejected");
      if (failed && interrupted()) return;
      const read: TrackerAccess = {
        accounts: forge.status === "fulfilled" ? forge.value.accounts : [],
        known: forge.status === "fulfilled",
        forge: forge.status === "fulfilled" ? forge.value.capabilities : [],
        linear: forge.status === "fulfilled" ? forge.value.linear : null,
        linearAccounts: linear.status === "fulfilled" ? linear.value : [],
        mappings: teams.status === "fulfilled" ? teams.value : [],
        jira: jiraRead.status === "fulfilled" ? jiraRead.value : null,
      };
      if (memory.keepAccess(read)) {
        // Another account, or one that may do something else: what was read
        // before this visit is not shown for it.
        setGroups((now) => now.filter((group) => group.generation !== REMEMBERED));
      }
      // The daemon answers this from its own files, so a refusal is an
      // older daemon that has no Jira, not a tracker that failed.
      setJira(jiraRead.status === "fulfilled" ? jiraRead.value : null);
      const failures: string[] = [];
      if (forge.status === "fulfilled") {
        setAccounts(forge.value.accounts);
        setForgeCapabilities(forge.value.capabilities);
        setLinearCapabilities(forge.value.linear);
        setForgeAccountsKnown(true);
      } else {
        // Those of an earlier visit may be gone; an unread list has none.
        if (accountsAt.current === 0) setAccounts([]);
        failures.push(issueError(forge.reason));
      }
      if (linear.status === "fulfilled") {
        setLinearAccounts(linear.value);
      } else {
        failures.push(issueError(linear.reason));
      }
      if (teams.status === "fulfilled") {
        setMappings(teams.value);
      } else {
        failures.push(issueError(teams.reason));
      }
      setAccountsSession(session);
      setAccountsError(failures[0] ?? null);
    });
    return () => {
      cancelled = true;
    };
  }, [session, interrupted, memory, apis]);

  useEffect(() => {
    if (session === 0) return;
    let cancelled = false;
    apis.issues
      .issueFilters()
      .then((filters) => {
        if (!cancelled) setSavedFilters(filters);
      })
      .catch(() => {
        if (!cancelled && !interrupted()) setSavedFilters(null);
      });
    return () => {
      cancelled = true;
    };
  }, [session, interrupted, apis]);

  // Detect one forge remote per project; a project without one simply has no
  // forge group.
  useEffect(() => {
    if (session === 0 || projects.length === 0) return;
    let cancelled = false;
    let cut = false;
    const found: Record<string, ForgeRepoRef> = {};
    void eachLimited(
      projects,
      REMOTE_READS,
      async (project) => {
        try {
          const repo = await apis.issues.detectRepo(project.path);
          if (repo) found[project.id] = repo;
        } catch {
          // A workspace without a forge remote is not an error, but a dropped
          // connection does not say there is none.
          if (!cancelled && interrupted()) cut = true;
        }
      },
      () => cancelled || cut,
    ).then(() => {
      if (!cancelled && !cut) setDetected({ projects, session, repos: found });
    });
    return () => {
      cancelled = true;
    };
  }, [projects, session, interrupted, apis]);

  useEffect(() => {
    void linkReads;
    if (session === 0 || !selectedThreadId) return;
    let cancelled = false;
    apis.issues
      .threadIssues(selectedThreadId)
      .then((issues: ThreadIssue[]) => {
        if (!cancelled) {
          setLinks({
            threadId: selectedThreadId,
            keys: new Set(issues.map((issue) => issueKey(issue.scope, issue.issue_id))),
          });
        }
      })
      .catch(() => {
        if (!cancelled && !interrupted()) setLinks(null);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedThreadId, linkReads, session, interrupted, apis]);

  const mapped = useLatest({ mappings, jira });
  /**
   * Reads again where the projects' Linear issues, or their Jira issues, come
   * from, and says whether that is news. The listing is built from it, so news
   * reads the list again by itself.
   */
  const readMapping = useCallback(
    async (kind: "linear" | "jira", go: IssuePress): Promise<boolean> => {
      if (kind === "linear") {
        const [now, connected] = await Promise.all([
          go.issues.projectTeams(),
          // It can be mapped to an account that was connected since.
          go.issues.linearAccounts().catch(() => null),
        ]);
        memory.access = {
          ...memory.access,
          mappings: now,
          ...(connected ? { linearAccounts: connected } : {}),
        };
        if (JSON.stringify(now) === JSON.stringify(mapped.current.mappings)) return false;
        if (connected) setLinearAccounts(connected);
        setMappings(now);
        return true;
      }
      const now = await go.jira.overview();
      memory.access = { ...memory.access, jira: now };
      if (JSON.stringify(now) === JSON.stringify(mapped.current.jira)) return false;
      setJira(now);
      return true;
    },
    [memory],
  );
  /**
   * What was remembered of a refused source goes, also when nobody waits for these
   * pages any more: another visit would start with it.
   */
  const forgetRefused = useCallback(
    (pages: readonly { source: Source; cause?: unknown }[]) => {
      for (const { source, cause } of pages) {
        if (cause === undefined || !mayNotRead(cause)) continue;
        memory.forgetSource(source);
        if (!onScreen.current) for (const tell of [...memory.onLateSource]) tell(source);
        // The issue that is open from there goes as well, and its reads with it.
        setSelected((now) => (now && isListed(source, now.row) ? null : now));
      }
    },
    [memory],
  );
  /**
   * A listing that moved has its mapping read again. True when the list is read
   * again for that, so these pages are of no use.
   */
  const settleFailed = useCallback(
    async (pages: readonly { source: Source; cause?: unknown }[]): Promise<boolean> => {
      const moved = new Set<"linear" | "jira">();
      for (const { source, cause } of pages) {
        if (cause instanceof MovedListing && source.kind !== "forge") moved.add(source.kind);
      }
      const news = await Promise.all(
        [...moved].map((kind) => readMapping(kind, apis).catch(() => false)),
      );
      return news.includes(true);
    },
    [readMapping, apis],
  );

  // Build the account groups from visible projects, then read page one.
  useEffect(() => {
    void refresh;
    if (session === 0) return;
    if (listingSession.current !== session) {
      listingSession.current = session;
      // Everything is read again on a new connection: a page still on its way
      // from the old one belongs to rows about to be replaced.
      queryToken.current += 1;
      setGeneration(queryToken.current);
      setGroups((current) =>
        current.some((group) => group.loading)
          ? current.map((group) => ({ ...group, loading: false }))
          : current,
      );
    }
    // Every tracker needs the projects and the accounts; only forge trackers
    // also need each project's git remote. Linear starts as soon as its own
    // inputs are read, and forge groups join when remote detection finishes.
    // Until then the page stays loading, so "No issues to show" never shows
    // early. An offline window may never get a project list (no host to ask),
    // so offline stops waiting for it and the page shows what account
    // discovery said instead. Rows a full read left on screen wait for the
    // remotes too, and are then replaced at once.
    const onScreen = shown.current;
    const keepsRows = onScreen.landed !== 0 && onScreen.groups.length > 0;
    if (!projectsSettled || accountsSession !== session || (keepsRows && !reposReady)) {
      setLoading(true);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    const visible = projects.filter((project) => !hidden.has(project.id));
    const forgeSources: Source[] = [];
    for (const project of reposReady ? visible : []) {
      const repo = repos[project.id];
      if (!repo) continue;
      // Two accounts on one host are both valid; the person's choice for the
      // project decides, and only the named account is read.
      const account = accountOf(project, repo, accounts, accountChoices);
      if (!account) continue;
      const capabilities = issueCapabilitiesFor(
        "forge",
        account,
        forgeCapabilities,
        linearCapabilities,
      );
      if (!capabilities.read) continue;
      forgeSources.push({
        kind: "forge",
        accountId: account.account_id,
        repo,
        page: 0,
        hasMore: false,
      });
    }
    const chosenSources: Source[] = [];
    // Without Linear's capabilities there is nothing safe to ask it for: the
    // field is absent unless the daemon knows Linear can read issues.
    if (linearCapabilities?.issues.read) {
      for (const project of visible) {
        const mapping = mappings.find((candidate) => candidate.project_id === project.id);
        if (mapping) {
          chosenSources.push({
            kind: "linear",
            accountId: mapping.account_id,
            projectId: project.id,
            teamId: mapping.team_id,
            page: 0,
            cursor: null,
            hasMore: false,
          });
        }
      }
    }
    // Jira needs no git remote either, so it loads with Linear.
    for (const project of jira?.capabilities.read ? visible : []) {
      const binding = jira?.bindings.find((candidate) => candidate.project_id === project.id);
      if (binding) {
        chosenSources.push({
          kind: "jira",
          accountId: binding.account_id,
          projectId: project.id,
          jiraProjectId: binding.project.id,
          page: 0,
          cursor: null,
          hasMore: false,
        });
      }
    }
    const sources = [...forgeSources, ...chosenSources];
    const listingKey = [
      chosenSources.map(sourceSignatureKey).join("|"),
      filter,
      search,
      String(refresh),
      String(session),
    ].join("\n");
    // Remote detection finishing only adds forge trackers. If the Linear-only
    // listing for the same query already landed, read just the forge sources
    // and keep every other tracker's rows and cursor.
    const prior = linearOnly.current;
    const addForge =
      reposReady &&
      prior?.landed === true &&
      prior.key === listingKey &&
      prior.token === queryToken.current;
    linearOnly.current = reposReady ? null : { key: listingKey, token: 0, landed: false };
    if (addForge) {
      sourceSignature.current = sources.map(sourceSignatureKey).join("|");
    }
    // A different set of sources starts a new generation. Pages still in
    // flight for the old set are discarded when they land, so a hidden
    // project's delayed page cannot add its rows back to the list. The
    // signature names the account and, for Linear, the team as well: either
    // one changing means the rows on screen belong to a listing that no
    // longer exists.
    const signature = sources.map(sourceSignatureKey).join("|");
    if (sourceSignature.current !== signature) {
      sourceSignature.current = signature;
      queryToken.current += 1;
      setGeneration(queryToken.current);
    }
    const token = queryToken.current;
    if (linearOnly.current) linearOnly.current.token = token;
    const fetched = addForge ? forgeSources : sources;
    const land = () => {
      if (linearOnly.current) linearOnly.current.landed = true;
      setRowsSession(session);
      if (reposReady) setLanded(session);
      setLoading(!reposReady);
    };
    if (fetched.length === 0) {
      if (!addForge) setGroups([]);
      land();
      return;
    }
    // Rows on screen are replaced by as many pages as there are by then, one
    // that is still on its way included, so the list keeps its length and its
    // place. Another filter or search emptied it first.
    const depth = (source: Source): number => {
      const key = sourceSignatureKey(source);
      for (const group of shown.current.groups) {
        const known = group.sources.find((each) => sourceSignatureKey(each) === key);
        if (known) return known.page + (group.loading && known.hasMore ? 1 : 0);
      }
      return 1;
    };
    const superseded = () => cancelled || token !== queryToken.current;
    const readAll = async (): Promise<Pages[]> => {
      let results: Pages[] = fetched.map((source) => ({ source, rows: [], error: null }));
      // Again when Load more went further while another source was still read.
      while (!superseded() && results.some((result) => shallow(result, depth(result.source)))) {
        results = await Promise.all(
          results.map((from) => readPages(apis, from, depth, filter, search || null, superseded)),
        );
      }
      return results;
    };
    void readAll().then(async (results) => {
      forgetRefused(results);
      if (superseded()) return;
      if (results.some((result) => result.error !== null) && interrupted()) return;
      if ((await settleFailed(results)) || superseded()) return;
      const byAccount = new Map<string, Group>();
      listings.current += 1;
      const listing = listings.current;
      for (const result of results) {
        const kind = result.source.kind;
        const key = trackerKey(kind, result.source.accountId);
        const account =
          kind === "forge"
            ? accounts.find((candidate) => candidate.account_id === result.source.accountId)
            : kind === "jira"
              ? jira?.accounts.find((candidate) => candidate.account_id === result.source.accountId)
              : linearAccounts.find(
                  (candidate) => candidate.account_id === result.source.accountId,
                );
        if (!account) continue;
        const group =
          byAccount.get(key) ??
          ({
            key,
            label: groupLabel(kind, account),
            accountId: result.source.accountId,
            kind,
            rows: [],
            hasMore: false,
            loading: false,
            error: null,
            sources: [],
            generation: token,
            listing,
            capabilities:
              kind === "jira" && jira
                ? jira.capabilities
                : issueCapabilitiesFor(
                    kind === "forge" ? "forge" : "linear",
                    account as ForgeAccount | LinearAccount,
                    forgeCapabilities,
                    linearCapabilities,
                  ),
          } satisfies Group);
        group.rows = mergeRows(group.rows, result.rows);
        group.hasMore = group.hasMore || result.source.hasMore;
        group.error = group.error ?? result.error;
        group.sources.push(result.source);
        byAccount.set(key, group);
      }
      const built = [...byAccount.values()];
      setGroups((current) =>
        // Forge groups come first, as in a full read.
        addForge ? [...built, ...current.filter((group) => group.kind !== "forge")] : built,
      );
      land();
    });
    return () => {
      cancelled = true;
    };
  }, [
    session,
    interrupted,
    projectsSettled,
    reposReady,
    accountsSession,
    accounts,
    forgeCapabilities,
    linearCapabilities,
    linearAccounts,
    mappings,
    jira,
    projects,
    repos,
    hidden,
    accountChoices,
    filter,
    search,
    refresh,
    apis,
    forgetRefused,
    settleFailed,
  ]);

  // A filter one of the shown trackers cannot honour is not offered; if it
  // was selected before the tracker changed, fall back to open.
  const canMention = filterSupported(groups, "mentioning");
  const canAssign = filterSupported(groups, "assigned");
  const canCreate = filterSupported(groups, "created");
  useEffect(() => {
    if (
      (filter === "mentioning" && !canMention) ||
      (filter === "assigned" && !canAssign) ||
      (filter === "created" && !canCreate)
    ) {
      queryToken.current += 1;
      setGeneration(queryToken.current);
      setGroups([]);
      setFilter("open");
    }
  }, [filter, canMention, canAssign, canCreate]);

  // What the next visit starts from. The issue on screen is kept only for a
  // layout that mounts the page again, such as a phone turned sideways.
  useEffect(() => {
    memory.repos = repos;
    memory.savedFilters = savedFilters;
    memory.filter = filter;
    memory.search = search;
    memory.keepGroups(groups);
    memory.open = selected && { ...selected, reading };
  }, [memory, repos, savedFilters, filter, search, groups, selected, reading]);
  useEffect(
    () => () => {
      if (!onThisPage()) memory.open = null;
    },
    [memory],
  );
  // A new list has no place, and a hidden one may lose it.
  const listBox = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!onIssue && listBox.current) listBox.current.scrollTop = memory.top;
  }, [onIssue, memory]);

  const loadMore = useCallback(
    async (group: Group) => {
      // A group from an earlier listing is superseded: page two of it would
      // belong to rows the page no longer shows.
      if (group.generation !== queryToken.current) return;
      const token = queryToken.current;
      const active = group.sources.filter((source) => source.hasMore);
      if (active.length === 0) return;
      setGroups((current) =>
        current.map((item) =>
          item.key === group.key && item.listing === group.listing
            ? { ...item, loading: true }
            : item,
        ),
      );
      const additions = await Promise.all(
        active.map(async (source) => {
          try {
            const next = await readNextPage(apis, source, filter, search || null);
            return { ...next, error: null as string | null, gone: false, cause: undefined };
          } catch (cause) {
            const gone = isGone(cause);
            return {
              rows: [] as IssueRow[],
              // A failed page is temporary: the source keeps its continuation
              // so Load more can try the same page again. A refused one is
              // not, and takes the pages before it along.
              source: gone ? { ...source, hasMore: false } : source,
              error: pageError(cause),
              gone,
              cause: cause as unknown,
            };
          }
        }),
      );
      forgetRefused(additions);
      if (token !== queryToken.current) return;
      if ((await settleFailed(additions)) || token !== queryToken.current) return;
      if (additions.some(({ cause }) => cause instanceof MovedListing && cause.isStale)) {
        // The same mapping, and still no way on from here: the list starts again at
        // its first page, and reads as many as there were with the one asked for.
        setRefresh((value) => value + 1);
        return;
      }
      // A page the connection cut off is no answer from the tracker: the rows
      // are read again once it is back.
      const cut = additions.some((addition) => addition.error !== null) && interrupted();
      setGroups((current) =>
        current.map((item) => {
          // A refresh meanwhile went as deep as this page if the tracker still
          // has it. If it stopped before, the page is of a list that is gone.
          if (item.key !== group.key || item.listing !== group.listing) return item;
          // A second press may have read the same pages.
          const news = additions.filter((addition) => {
            const known = item.sources.find(
              (each) => sourceKey(each) === sourceKey(addition.source),
            );
            if (!known) return false;
            return addition.error === null
              ? addition.source.page > known.page
              : addition.source.page === known.page;
          });
          const gone = news.filter((addition) => addition.gone);
          const rows = news.reduce(
            (all, addition) => mergeRows(all, addition.rows),
            item.rows.filter((row) => !gone.some(({ source }) => isFrom(source, row.scope))),
          );
          const errors = news
            .map((addition) => addition.error)
            .filter((message): message is string => Boolean(message));
          const updated = new Map(
            news.map((addition) => [sourceKey(addition.source), addition.source]),
          );
          const sources = item.sources.map((source) => updated.get(sourceKey(source)) ?? source);
          return {
            ...item,
            rows,
            hasMore: sources.some((source) => source.hasMore),
            loading: false,
            error: cut ? null : (errors[0] ?? null),
            sources,
          };
        }),
      );
    },
    [filter, search, interrupted, apis, forgetRefused, settleFailed],
  );

  const toggleProject = (projectId: string) => {
    const isHidden = !hidden.has(projectId);
    const change = (current: Iterable<string>) => {
      const others = [...current].filter((id) => id !== projectId);
      return isHidden ? [...others, projectId] : others;
    };
    setHidden((current) => new Set(change(current)));
    // A blocked storage still leaves the toggle working for this session.
    changeKey(HIDDEN_PROJECTS, (stored) => JSON.stringify(change(textsIn(stored))));
  };

  const filters = ISSUE_FILTERS.filter((key) => filterSupported(groups, key));
  const threadId = selectedThreadId;
  const chooseAccount = (projectId: string, accountId: string) => {
    setAccountChoices((current) => ({ ...current, [projectId]: accountId }));
    // A blocked storage still leaves the choice working for this session.
    changeKey(PROJECT_ACCOUNTS, (stored) =>
      JSON.stringify({ ...recordIn(stored), [projectId]: accountId }),
    );
  };
  // Bitbucket Cloud's tracker was removed by Atlassian; each such project
  // says so instead of sending a request that cannot work.
  const unavailableProjects = projects
    .filter((project) => !hidden.has(project.id))
    .filter((project) => repos[project.id]?.forge === "bitbucket");
  // A project whose repository no connected account serves is named like the
  // pull request page names it, instead of silently missing from the list.
  // Wait for the account list before saying an account is missing, and say
  // nothing at all when that list failed to load: an unread list is not an
  // empty one. Bitbucket is already explained by its own note.
  const unmatchedProjects =
    !accountsReady || !forgeAccountsKnown
      ? []
      : projects
          .filter((project) => !hidden.has(project.id))
          .filter((project) => {
            const repo = repos[project.id];
            return (
              repo !== undefined &&
              repo.forge !== "bitbucket" &&
              accountsForRepo(accounts, repo).length === 0
            );
          });

  // Where a new issue can go: each visible project's repository, once, and
  // its Linear team. Only a project's own repository is writable.
  const issueTargets: IssueTarget[] = [];
  for (const project of projects) {
    if (hidden.has(project.id)) continue;
    const repo = repos[project.id];
    const account = repo && accountOf(project, repo, accounts, accountChoices);
    if (repo && account) {
      const capabilities = issueCapabilitiesFor("forge", account, forgeCapabilities);
      const key = `forge:${account.account_id}:${repo.base_url}:${repo.owner}/${repo.repo}`;
      if (capabilities.create && !issueTargets.some((known) => known.key === key)) {
        issueTargets.push({
          key,
          label: `${repo.owner}/${repo.repo}`,
          accountId: account.account_id,
          capabilities,
          current: accountsReady && forgeAccountsKnown && reposReady,
          kind: "forge",
          repo,
        });
      }
    }
    const mapping = mappings.find((candidate) => candidate.project_id === project.id);
    const key = mapping ? linearTarget(mapping) : "";
    if (
      mapping &&
      linearCapabilities?.issues.create &&
      !issueTargets.some((known) => known.key === key)
    ) {
      issueTargets.push({
        key,
        label: linearTeamLabel(mapping),
        accountId: mapping.account_id,
        capabilities: linearCapabilities.issues,
        current: accountsReady,
        kind: "linear",
        projectId: project.id,
        expected: { account_id: mapping.account_id, team_id: mapping.team_id },
      });
    }
    const binding = jira?.bindings.find((candidate) => candidate.project_id === project.id);
    const jiraKey = binding ? jiraTarget(binding) : "";
    if (
      jira?.capabilities.create &&
      binding &&
      !issueTargets.some((known) => known.key === jiraKey)
    ) {
      issueTargets.push({
        key: jiraKey,
        label: jiraBindingLabel(binding),
        accountId: binding.account_id,
        capabilities: jira.capabilities,
        current: accountsReady,
        kind: "jira",
        projectId: project.id,
        expected: { account_id: binding.account_id, jira_project_id: binding.project.id },
      });
    }
  }
  const pressNew = useIssuePress(accountsReady);
  /** Whether a project still files where the dialog says; what it says is brought up to date. */
  const recheckTarget = async (target: IssueTarget, go: IssuePress): Promise<boolean> => {
    if (target.kind === "forge") return true;
    await readMapping(target.kind, go);
    if (target.kind === "linear") {
      const mapping = memory.access.mappings.find((each) => each.project_id === target.projectId);
      return mapping !== undefined && linearTarget(mapping) === target.key;
    }
    const binding = memory.access.jira?.bindings.find(
      (each) => each.project_id === target.projectId,
    );
    return binding !== undefined && jiraTarget(binding) === target.key;
  };
  // What the open issue's account may do now. A row of an earlier visit brings
  // the capabilities of then, which allow nothing.
  const capabilitiesNow = (() => {
    if (!selected) return null;
    const { row, capabilities } = selected;
    const account = accounts.find((candidate) => candidate.account_id === row.accountId);
    const now =
      row.scope.tracker === "forge"
        ? account && issueCapabilitiesFor("forge", account, forgeCapabilities, linearCapabilities)
        : row.scope.tracker === "jira"
          ? jira?.capabilities
          : linearCapabilities?.issues;
    return now ?? capabilities;
  })();
  const newIssueButton =
    issueTargets.length > 0 ? (
      <button
        type="button"
        className={isPhone ? "navbtn" : "q-btn secondary"}
        aria-label={t("create.title")}
        onClick={() => setCreating(true)}
      >
        {isPhone ? (
          <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
        ) : (
          t("create.title")
        )}
      </button>
    ) : null;
  const savedMenu = savedFilters ? (
    <SavedFilters
      phone={isPhone}
      filters={savedFilters}
      filter={filter}
      query={search}
      api={() => apis.issues}
      onChange={setSavedFilters}
      onApply={(saved) => {
        const term = saved.query ?? "";
        setSearchInput(term);
        applyQuery(saved.filter, term);
      }}
    />
  ) : null;

  const projectsMenu = (
    <Menu>
      {/* On a phone, Projects is an icon in the nav bar, so the filters
          keep the whole width. */}
      <MenuTrigger
        className={isPhone ? "navbtn" : "q-btn ghost q-inline-end"}
        aria-label={t("projects.label")}
      >
        {isPhone ? (
          <FolderIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
        ) : (
          t("projects.label")
        )}
      </MenuTrigger>
      <MenuContent align="end" className="w-64">
        {projects.length === 0 ? (
          <MenuFooter>{t("projects.none")}</MenuFooter>
        ) : (
          projects.map((project) => {
            const repo = repos[project.id];
            const candidates = repo ? accountsForRepo(accounts, repo) : [];
            const chosen = repo && accountOf(project, repo, accounts, accountChoices);
            return (
              <MenuGroup
                key={project.id}
                aria-label={project.name}
                className="not-first:-mx-1 not-first:mt-1 not-first:border-t not-first:border-border not-first:px-1 not-first:pt-1"
              >
                <MenuCheckboxItem
                  value={project.id}
                  checked={!hidden.has(project.id)}
                  onCheckedChange={() => toggleProject(project.id)}
                >
                  {project.name}
                </MenuCheckboxItem>
                {candidates.length > 1 ? (
                  <MenuRadioGroup
                    value={chosen?.account_id ?? ""}
                    onValueChange={(accountId: string) => chooseAccount(project.id, accountId)}
                    aria-label={t("projects.accountFor", { name: project.name })}
                  >
                    {candidates.map((candidate) => (
                      <MenuRadioItem key={candidate.account_id} value={candidate.account_id}>
                        {candidate.username ?? candidate.display_name ?? candidate.account_id}
                      </MenuRadioItem>
                    ))}
                  </MenuRadioGroup>
                ) : null}
              </MenuGroup>
            );
          })
        )}
      </MenuContent>
    </Menu>
  );

  return (
    <main className="q-main" aria-label={t("title")}>
      {onIssue ? (
        <div className="q-ph-nav">
          <PhoneBackButton label={t("title")} onClick={() => setReading(false)} />
          <span />
        </div>
      ) : isPhone ? (
        <PhoneLargeTitle
          title={t("title")}
          // Issues has no tab of its own, so it says where it goes back to.
          back={
            <PhoneBackButton label={t("sidebar:inbox")} onClick={() => goUp({ kind: "inbox" })} />
          }
          actions={
            <>
              {newIssueButton}
              {savedMenu}
              {projectsMenu}
            </>
          }
        />
      ) : null}
      <header className="q-page-head q-issues-head" hidden={onIssue}>
        {isPhone ? null : <h1>{t("title")}</h1>}
        <form
          className="q-issues-search"
          aria-label={t("search.label")}
          onSubmit={(event) => {
            event.preventDefault();
            runSearch(searchInput.trim());
          }}
        >
          <SearchIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
          <input
            aria-label={t("search.label")}
            placeholder={t("search.placeholder")}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            value={searchInput}
            onChange={(event) => setSearchInput(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape" && (searchInput || search)) {
                event.preventDefault();
                event.stopPropagation();
                setSearchInput("");
                if (search) runSearch("");
              }
            }}
          />
          {searchInput || search ? (
            <button
              type="button"
              className="q-link"
              onClick={() => {
                setSearchInput("");
                runSearch("");
              }}
            >
              {t("search.clear")}
            </button>
          ) : null}
        </form>
        <SegmentedControl
          className="phone:w-full phone:overflow-x-auto phone:[scrollbar-width:none] phone:[&>[data-slot=segmented-control-item]]:flex-auto"
          aria-label={t("filters.label")}
          value={filter}
          onValueChange={(value) => {
            if (value) changeFilter(value as typeof filter);
          }}
        >
          {filters.map((key) => (
            <SegmentedControlItem key={key} value={key}>
              {t(`filters.${key}`)}
            </SegmentedControlItem>
          ))}
        </SegmentedControl>
        <span className="grow" />
        {isPhone ? null : (
          <>
            {savedMenu}
            {newIssueButton}
            {projectsMenu}
          </>
        )}
      </header>
      <NewIssueDialog
        host={host}
        open={creating}
        onOpenChange={setCreating}
        targets={issueTargets}
        settled={accountsReady && reposReady}
        press={pressNew}
        recheck={recheckTarget}
        onCreated={(row, capabilities) => {
          // Another account may read there by the time the tracker answered.
          if (isRead(readersNow.current, row)) {
            setSelected({ row, capabilities });
            setReading(true);
          }
          setRefresh((value) => value + 1);
        }}
        onUnconfirmed={() => setRefresh((value) => value + 1)}
      />

      <div className="q-issues-body">
        {/* Outside the list, whose aria-busy would hold the announcement, and
            over it, so the rows keep their place. */}
        {outdated && !onIssue ? (
          <p
            className="q-issues-outdated"
            // A second visit reads quickly: it says so only when it does not.
            data-quiet={(landed === REMEMBERED && !lost) || undefined}
            role="status"
          >
            {!lost
              ? t("common:refreshing")
              : connection === "offline"
                ? t("shell:offline.offline")
                : t("shell:offline.reconnecting")}
          </p>
        ) : null}
        {/* Busy only while shown rows refresh; the first load is its own
            loading region, whose announcement an aria-busy ancestor would hold. */}
        <div
          ref={listBox}
          className="q-issues-list"
          hidden={onIssue}
          onScroll={(event) => {
            const box = event.currentTarget;
            if (box.clientHeight > 0) memory.top = box.scrollTop;
          }}
          aria-busy={((loading || outdated) && groups.length > 0) || undefined}
        >
          {loading && groups.length === 0 ? <IssueListSkeleton label={t("reading")} /> : null}
          {accountsError ? (
            <div className="q-issues-note q-danger" role="alert">
              {accountsError}
            </div>
          ) : null}
          {error ? (
            <div className="q-issues-note q-danger" role="alert">
              {error}
            </div>
          ) : null}
          {unavailableProjects.map((project) => (
            <div key={project.id} className="q-issues-note" role="note">
              <Trans
                t={t}
                i18nKey="bitbucket"
                values={{ name: project.name }}
                components={{ strong: <strong /> }}
              />
            </div>
          ))}
          {unmatchedProjects.map((project) => {
            const repo = repos[project.id];
            if (!repo) return null;
            return (
              <div key={project.id} className="q-issues-note" role="note">
                <Trans
                  t={t}
                  i18nKey="noAccount"
                  values={{ name: project.name, forge: forgeLabel(repo.forge) }}
                  components={{ strong: <strong /> }}
                />
              </div>
            );
          })}
          {!loading &&
          !error &&
          !accountsError &&
          groups.length === 0 &&
          unavailableProjects.length === 0 &&
          unmatchedProjects.length === 0 ? (
            <div className="q-empty q-issues-empty">
              <CircleDotIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
              <h3>{t("empty.title")}</h3>
              <p>{t("empty.body")}</p>
            </div>
          ) : null}
          {groups.map((group) => (
            <section key={group.key} className="q-issues-group" aria-label={group.label}>
              <header className="q-issues-group-head">
                <span>{group.label}</span>
                <span className="q-faint">{formatNumber(group.rows.length)}</span>
              </header>
              {group.error ? <p className="q-issues-note q-danger">{group.error}</p> : null}
              {group.rows.map((row) => (
                <button
                  key={row.key}
                  type="button"
                  className="q-issue-row"
                  aria-current={
                    selected?.row.key === row.key && selected.row.accountId === row.accountId
                      ? "true"
                      : undefined
                  }
                  onClick={() => {
                    setSelected({ row, capabilities: group.capabilities });
                    setReading(true);
                  }}
                >
                  <CircleDotIcon
                    className={row.state === "closed" ? "q-icon s14 q-faint" : "q-icon s14 q-ok"}
                    strokeWidth={1.5}
                    aria-hidden
                  />
                  <span className="q-issue-num">{row.number}</span>
                  <span className="q-issue-title">{row.title}</span>
                  <span className="q-issue-metas">
                    {row.repository ? <span>{row.repository}</span> : null}
                    {row.assignees.length > 0 ? <span>{row.assignees[0]}</span> : null}
                    <span>{relativeIssueAge(row.updatedAt)}</span>
                  </span>
                </button>
              ))}
              {group.loading ? (
                <LoadingState label={t("common:loading")}>
                  <IssueRowsSkeleton rows={3} />
                </LoadingState>
              ) : null}
              {group.hasMore ? (
                <ActButton
                  className="q-btn ghost q-issues-more"
                  busy={group.loading}
                  disabled={lost || group.generation !== generation}
                  onClick={() => void loadMore(group)}
                >
                  {t("loadMore")}
                </ActButton>
              ) : null}
            </section>
          ))}
        </div>
        <div className="q-issues-detail" hidden={isPhone && !onIssue}>
          {selected && host === null ? (
            <IssueDetailSkeleton row={selected.row} label={t("detail.reading")} />
          ) : selected && host !== null && selected.row.scope.tracker === "jira" ? (
            <JiraIssueDetail
              key={`${selected.row.key}:${selected.row.accountId}`}
              host={host}
              row={selected.row}
              capabilities={capabilitiesNow ?? selected.capabilities}
              held={isHeld}
              threadId={threadId}
              linked={linked.has(selected.row.key)}
              fallback={<IssueDetailSkeleton row={selected.row} label={t("detail.reading")} />}
              memory={memory}
              reader={apis.jira}
              session={session}
              interrupted={interrupted}
              onChanged={() => {
                setRefresh((value) => value + 1);
              }}
              onLinkChange={() => {
                setLinkReads((value) => value + 1);
                if (threadId) notifyThreadIssueLinks(threadId);
              }}
            />
          ) : selected && host !== null ? (
            <IssueDetail
              // The pane stays mounted for the same issue and account, so an
              // unsaved edit survives saving another one in the pane. The
              // list is refreshed separately.
              key={`${selected.row.key}:${selected.row.accountId}`}
              host={host}
              row={selected.row}
              capabilities={capabilitiesNow ?? selected.capabilities}
              held={isHeld}
              memory={memory}
              reader={apis.issues}
              threadId={threadId}
              linked={linked.has(selected.row.key)}
              session={session}
              interrupted={interrupted}
              onChanged={() => {
                setRefresh((value) => value + 1);
              }}
              onLinkChange={() => {
                setLinkReads((value) => value + 1);
                if (threadId) notifyThreadIssueLinks(threadId);
              }}
            />
          ) : (
            <div className="q-empty q-issues-empty">
              <CircleDotIcon className="q-icon s22 q-faint" strokeWidth={1.5} aria-hidden />
              <h3>{t("select.title")}</h3>
              <p>{t("select.body")}</p>
            </div>
          )}
        </div>
      </div>
    </main>
  );
}

/** Names where a project's new issues go. */
const linearTarget = (mapping: LinearProjectTeam) =>
  `linear:${mapping.account_id}:${mapping.team_id}`;
const jiraTarget = (binding: JiraOverview["bindings"][number]) =>
  `jira:${binding.account_id}:${binding.project.id}`;

function sourceKey(source: Source): string {
  return source.kind === "forge"
    ? `forge:${source.repo.base_url}:${source.repo.owner}/${source.repo.repo}`
    : `${source.kind}:${source.projectId}`;
}

/**
 * The identity of a listing. It names the account and the Linear team or Jira
 * project, so switching either one starts a new generation even though the
 * source itself (`sourceKey`) is matched as before.
 */
function sourceSignatureKey(source: Source): string {
  if (source.kind === "jira") {
    return `jira:${source.accountId}:${source.projectId}:${source.jiraProjectId}`;
  }
  return source.kind === "forge"
    ? `forge:${source.accountId}:${source.repo.base_url}:${source.repo.owner}/${source.repo.repo}`
    : `linear:${source.accountId}:${source.projectId}:${source.teamId}`;
}

function stateTone(state: ForgeIssueState): string {
  return state === "closed" ? "q-faint" : "q-ok";
}

type CloseReason = "completed" | "not_planned" | "duplicate";

const ISSUE_TITLE_WIDTHS = ["64%", "48%", "72%", "56%", "40%", "60%"];

/** Issue rows shaped like `.q-issue-row`: state dot, number, title, age. */
function IssueRowsSkeleton({ rows }: { rows: number }) {
  return (
    <>
      {ISSUE_TITLE_WIDTHS.slice(0, rows).map((width) => (
        <div key={width} className="q-issue-row">
          <Skeleton shape="circle" width={14} height={14} />
          <Skeleton width={26} height={9} />
          <span className="q-issue-title">
            <Skeleton width={width} height={10} />
          </span>
          <span className="q-issue-metas">
            <Skeleton width={32} height={9} />
          </span>
        </div>
      ))}
    </>
  );
}

function IssueListSkeleton({ label }: { label: string }) {
  return (
    <LoadingState label={label}>
      <div className="q-issues-group-head">
        <Skeleton width={120} height={10} />
      </div>
      <IssueRowsSkeleton rows={6} />
    </LoadingState>
  );
}

/** One comment: author and age, then two lines. */
function CommentSkeleton() {
  return (
    <div className="q-issue-comment">
      <div className="q-issue-comment-skel-head">
        <Skeleton width={84} height={10} />
        <Skeleton width={40} height={8} />
      </div>
      <SkeletonText lines={2} />
    </div>
  );
}

/**
 * The detail pane before the issue was read: what the pressed row says of it,
 * in its final place, and bars for the rest. Nothing can be done with it.
 */
function IssueDetailSkeleton({ row, label }: { row: IssueRow; label: string }) {
  return (
    <div className="q-issues-detail-inner">
      <div className="q-issues-detail-head">
        <span className={`q-issue-state ${stateTone(row.state)}`}>
          {issueStateLabel(row.state)}
        </span>
        <span className="q-faint">{row.number}</span>
        <span className="q-faint">{row.tracker}</span>
        <span style={{ flex: 1 }} />
        <Skeleton shape="block" width={72} height={26} />
      </div>
      <h2>{row.title}</h2>
      <IssueMeta assignees={row.assignees} labels={row.labels} />
      <LoadingState label={label}>
        <SkeletonText lines={4} className="q-issue-skel-body" />
        <CommentSkeleton />
      </LoadingState>
    </div>
  );
}

function IssueMeta({
  author,
  assignees,
  labels,
}: {
  author?: string | null | undefined;
  assignees: string[];
  labels: readonly { name: string }[];
}) {
  return (
    <div className="q-issues-detail-meta">
      {author ? <span>{author}</span> : null}
      {assignees.length > 0 ? <span>{formatList(assignees, "conjunction", "narrow")}</span> : null}
      {labels.length > 0 ? (
        <span className="q-issue-labels">
          {labels.map((label) => (
            <span key={label.name} className="q-issue-label">
              {label.name}
            </span>
          ))}
        </span>
      ) : null}
    </div>
  );
}

/** The editable Labels field's value, split on commas when saved. */
function labelsText(issue: ForgeIssue): string {
  // i18n-ignore-next-line: a list the person edits, not a sentence
  return issue.summary.labels.map((label) => label.name).join(", ");
}

/** The editable Assignees field's value, split on commas when saved. */
function assigneesText(issue: ForgeIssue): string {
  // i18n-ignore-next-line: a list the person edits, not a sentence
  return issue.summary.assignees.map((person) => person.login).join(", ");
}

function IssueDetail({
  host,
  row,
  capabilities,
  held,
  memory,
  reader,
  threadId,
  linked,
  session,
  interrupted,
  onChanged,
  onLinkChange,
}: {
  /** The computer the issue is read from. */
  host: HostId;
  row: IssueRow;
  capabilities: ForgeIssueCapabilities;
  /** What the account may do was not read on this visit yet: nothing is changed. */
  held: boolean;
  memory: IssuesMemory;
  /** The computer the page was opened on; every page of a read is asked of it. */
  reader: IssueApi;
  threadId: string | null;
  linked: boolean;
  /** The page's read of its trackers: a new one asks again for an issue that failed. */
  session: number;
  /** Whether the connection cut a failed read off (`useTrackerReads`). */
  interrupted: () => boolean;
  onChanged: () => void;
  onLinkChange: () => void;
}) {
  const { t } = useTranslation(["issues", "common"]);
  // What an earlier visit read is shown at once. Until this one's read answers,
  // and while it is read again, nothing can be changed.
  const detailKey = `${row.key}:${row.accountId}`;
  const [kept] = useState(() => memory.details.get(detailKey));
  const [forge, setForge] = useState<ForgeIssue | null>(kept?.forge ?? null);
  const [linear, setLinear] = useState<LinearIssue | null>(kept?.linear ?? null);
  const [comments, setComments] = useState<ForgeIssueComment[]>(kept?.comments ?? []);
  const [commentsCursor, setCommentsCursor] = useState<string | null>(null);
  const [linearCommentsCursor, setLinearCommentsCursor] = useState<string | null>(null);
  const [readOnly, setReadOnly] = useState(kept?.readOnly ?? false);
  const [loading, setLoading] = useState(true);
  const [answers, setAnswers] = useState(false);
  /** The last read answered, so what is shown can be worked on. */
  const fresh = answers && !held;
  /** One read of this visit did: the fields are there, if only to be read. */
  const [opened, setOpened] = useState(false);
  const [retries, setRetries] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [moreComments, setMoreComments] = useState(false);
  const pages = useCommentPages();
  const [closeReason, setCloseReason] = useState<CloseReason>("completed");
  const [duplicateNumber, setDuplicateNumber] = useState("");

  const repo = row.scope.tracker === "forge" ? row.scope.repo : null;
  const number = Number(row.id);
  const draft = useCommentDrafts(
    repo ? draftPlace(row.accountId, "issue", repo, number) : [row.accountId, "linear", row.id],
  );
  const comment = draft.read();
  const again = useReadAgain(session, error !== null);
  const mayWrite = !readOnly && row.scope.tracker === "forge" && capabilities.write;
  const canWrite = opened && mayWrite;
  const editable: IssueField[] = canWrite ? ["title", "body"] : [];
  if (canWrite && capabilities.labels) editable.push("labels");
  if (canWrite && capabilities.assignees) editable.push("assignees");
  const known: IssueText | null = forge
    ? {
        title: forge.summary.title,
        body: forge.body,
        labels: labelsText(forge),
        assignees: assigneesText(forge),
      }
    : linear
      ? { title: linear.summary.title, body: linear.description, labels: "", assignees: "" }
      : null;
  const saved = fresh ? known : null;
  const edits = useIssueEdits({ host, row, tracker: saved, editable });
  const { savedElsewhere } = edits;

  /** Not to be read any more. */
  const forgetIssue = useCallback(() => {
    setForge(null);
    setLinear(null);
    setComments([]);
    setCommentsCursor(null);
    setLinearCommentsCursor(null);
  }, []);
  const reading = useIssueReading(memory, detailKey, mayNotRead, () => {
    forgetIssue();
    setAnswers(false);
    setRetries((value) => value + 1);
  });
  useEffect(() => {
    void again;
    void savedElsewhere;
    void retries;
    let cancelled = false;
    setLoading(true);
    setAnswers(false);
    const answered = () => {
      setError(null);
      setLoading(false);
      setAnswers(true);
      setOpened(true);
    };
    const failed = (cause: unknown) => {
      if (cancelled) return;
      interrupted();
      if (mayNotRead(cause)) {
        forgetIssue();
      }
      setError(issueError(cause));
      setLoading(false);
    };
    if (row.scope.tracker === "forge" && repo) {
      const commentPage = async (cursor: string | null) => {
        const page = await reading(reader.forgeIssueComments(row.accountId, repo, number, cursor));
        return { comments: page.comments, next: page.next_cursor };
      };
      // Two requests at once, and only the first failure ends them both: a refusal that
      // comes after one in passing is heard all the same.
      const heard = <T,>(read: Promise<T>): Promise<T> => {
        read.catch((cause: unknown) => {
          if (mayNotRead(cause)) failed(cause);
        });
        return read;
      };
      Promise.all([
        heard(reading(reader.getForgeIssue(row.accountId, repo, number))),
        heard(pages.reread(commentPage(null), commentPage)),
      ])
        .then(([detail, page]) => {
          if (cancelled) return;
          setForge(detail.issue);
          setComments(page.comments);
          setCommentsCursor(page.next);
          setReadOnly(detail.readOnly);
          answered();
        })
        .catch(failed);
    } else {
      const read = (cursor: string | null) =>
        reading(reader.getLinearIssue(row.accountId, row.id, cursor));
      const commentPage = async (from: ReturnType<typeof read>) => {
        const { issue } = await from;
        return { comments: issue.comments, next: issue.comments_next_cursor };
      };
      const detail = read(null);
      Promise.all([
        detail,
        pages.reread(commentPage(detail), (cursor) => commentPage(read(cursor))),
      ])
        .then(([{ issue, readOnly: readOnlyIssue }, page]) => {
          if (cancelled) return;
          setLinear({ ...issue, comments: page.comments });
          setLinearCommentsCursor(page.next);
          setReadOnly(readOnlyIssue);
          answered();
        })
        .catch(failed);
    }
    return () => {
      cancelled = true;
      pages.stop();
    };
  }, [
    row.id,
    row.accountId,
    row.scope,
    repo,
    number,
    again,
    savedElsewhere,
    retries,
    interrupted,
    reading,
    forgetIssue,
    pages,
    reader,
  ]);

  useEffect(() => {
    if (!fresh) return;
    memory.details.set(detailKey, {
      ...(forge ? { forge } : {}),
      ...(linear ? { linear } : {}),
      comments,
      readOnly,
    });
  }, [fresh, forge, linear, comments, readOnly, memory, detailKey]);

  const summary = forge?.summary ?? linear?.summary ?? null;
  const state: ForgeIssueState = summary
    ? "state" in summary
      ? summary.state
      : linearStateIsClosed(summary.state_type)
        ? "closed"
        : "open"
    : row.state;
  const webUrl = summary && "url" in summary ? summary.url : (forge?.summary.web_url ?? row.webUrl);
  // The header reads what the detail returned, so labels and assignees a
  // stale list row carries never replace the tracker's current answer.
  const detailAssignees = forge
    ? forge.summary.assignees.map((person) => person.login)
    : linear
      ? linear.summary.assignees
      : row.assignees;
  const detailLabels: Array<{ name: string; color: string | null }> = forge
    ? forge.summary.labels
    : linear
      ? linear.summary.labels.map((name) => ({ name, color: null }))
      : row.labels;

  const press = useIssuePress(fresh);
  const hold = usePress();
  /**
   * Sends one change, unless the issue is being read again by now. When nobody
   * knows whether it was made, `lost` reads what the tracker has: before that is
   * on screen, nobody can tell whether to send it again.
   */
  const act = async (
    action: (go: IssuePress) => Promise<void>,
    lost: () => void = () => setRetries((value) => value + 1),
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

  const update = (change: Partial<ForgeIssueUpdate>, sent: FormDraft = {}) =>
    act(
      async (go) => {
        if (!repo) return;
        const result = await go.issues
          .updateForgeIssue(row.accountId, repo, number, {
            title: null,
            body: null,
            state: null,
            close_reason: null,
            duplicate_issue_id: null,
            labels: null,
            assignees: null,
            ...change,
          })
          .catch((cause: unknown) => {
            if (toProtoError(cause).code === "conflict") edits.refused();
            throw cause;
          });
        setForge(result.issue);
        setReadOnly(result.readOnly);
        // A field shows what the tracker saved, unless it holds an edit this
        // change did not send, or text typed since.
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

  const readMoreComments = async (action: () => Promise<void>) => {
    setMoreComments(true);
    setBusy(true);
    try {
      await action();
    } catch (cause) {
      if (mayNotRead(cause)) {
        // As when the issue itself is refused: nothing read before stays.
        forgetIssue();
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
      setMoreComments(false);
    }
  };

  const loadMoreComments = () =>
    readMoreComments(async () => {
      if (!repo || !commentsCursor) return;
      await pages.more(
        () => reading(reader.forgeIssueComments(row.accountId, repo, number, commentsCursor)),
        (page) => {
          setComments((current) => joined(current, page.comments));
          setCommentsCursor(page.next_cursor);
        },
      );
    });

  const loadMoreLinearComments = () =>
    readMoreComments(async () => {
      if (!linearCommentsCursor) return;
      await pages.more(
        () => reading(reader.getLinearIssue(row.accountId, row.id, linearCommentsCursor)),
        ({ issue }) => {
          setLinear((current) =>
            current ? { ...current, comments: joined(current.comments, issue.comments) } : issue,
          );
          setLinearCommentsCursor(issue.comments_next_cursor);
        },
      );
    });

  const postComment = () =>
    act(async (go) => {
      if (!comment.trim()) return;
      const settle = draft.send(comment);
      try {
        if (repo) {
          const posted = await go.issues.commentForgeIssue(row.accountId, repo, number, comment);
          setComments((current) => [...current, posted]);
        } else {
          const posted = await go.issues.commentLinearIssue(row.accountId, row.id, comment);
          setLinear((current) =>
            current ? { ...current, comments: [...current.comments, posted] } : current,
          );
        }
        settle(true);
      } catch (cause) {
        settle(false);
        throw cause;
      }
    });

  const toggleLink = () =>
    act(async (go) => {
      if (!threadId) return;
      if (linked) {
        await go.issues.unlinkIssue(threadId, row.scope, row.id);
      } else {
        await go.issues.linkIssue(threadId, row.accountId, row.scope, row.id);
      }
      onLinkChange();
    }, onLinkChange);

  // It stays until the next answer, and its button says that one is on its way.
  const failure = error ? (
    <p className="q-danger" role="alert">
      {error}{" "}
      <ActButton className="q-link" busy={loading} onClick={() => setRetries((value) => value + 1)}>
        {t("common:retry")}
      </ActButton>
    </p>
  ) : null;
  if (!known) {
    if (!failure) return <IssueDetailSkeleton row={row} label={t("detail.reading")} />;
    return (
      <div className="q-issues-detail-inner">
        <h2>{row.title}</h2>
        {failure}
      </div>
    );
  }

  const commentsFor = forge ? comments : (linear?.comments ?? []);
  const linkedPrs = forge?.linked_pull_requests ?? [];
  const linearPrs = linear?.linked_pull_requests ?? [];
  const canComment = opened && !readOnly && capabilities.comments;
  const duplicateInvalid =
    closeReason === "duplicate" && !/^[1-9][0-9]*$/.test(duplicateNumber.trim());
  const closeChange = (): Partial<ForgeIssueUpdate> => {
    if (!capabilities.close_reason) return { state: "closed" };
    return {
      state: "closed",
      close_reason: closeReason,
      duplicate_issue_id: closeReason === "duplicate" ? Number(duplicateNumber.trim()) : null,
    };
  };

  return (
    <article
      className="q-issues-detail-inner"
      aria-label={t("detail.label")}
      aria-busy={loading || undefined}
    >
      <header className="q-issues-detail-head">
        <span className={`q-issue-state ${stateTone(state)}`}>{issueStateLabel(state)}</span>
        <span className="q-faint">{row.number}</span>
        <span className="q-faint">{row.tracker}</span>
        <span style={{ flex: 1 }} />
        <a
          className="q-btn ghost"
          href={webUrl}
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
      {readOnly ? (
        <p className="q-issues-note">
          {row.scope.tracker === "linear" ? t("detail.readOnlyLinear") : t("detail.readOnlyForge")}
        </p>
      ) : null}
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
        <h2>{known.title}</h2>
      )}
      <IssueMeta
        author={summary && "author" in summary ? summary.author : null}
        assignees={detailAssignees}
        labels={detailLabels}
      />
      {canWrite ? (
        <textarea
          className="q-issue-body-input"
          aria-label={t("detail.descriptionLabel")}
          rows={8}
          value={edits.text("body", known.body)}
          readOnly={!fresh}
          onChange={(event) => edits.type("body", event.target.value)}
          onBlur={() => save(edits.leave("body"))}
        />
      ) : mayWrite ? (
        // The field it turns into, before it can be typed in.
        <div className="q-issue-body-input q-issue-body-kept">{known.body}</div>
      ) : (
        <div className="q-issue-description">
          <ForgeMarkdown text={known.body || t("detail.noDescription")} />
        </div>
      )}
      {canWrite && (capabilities.labels || capabilities.assignees) ? (
        <div className="q-issues-fields">
          {capabilities.labels ? (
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
          ) : null}
          {capabilities.assignees ? (
            <label>
              <span>{t("detail.assignees")}</span>
              <input
                value={edits.text("assignees", known.assignees)}
                readOnly={!fresh}
                onChange={(event) => edits.type("assignees", event.target.value)}
                onBlur={() => save(edits.leave("assignees"))}
                placeholder={t("detail.assigneesPlaceholder")}
              />
            </label>
          ) : null}
        </div>
      ) : null}
      <UnsavedEdits edits={edits} busy={busy || !fresh} onSave={save} />
      {canWrite ? (
        <div className="q-issues-actions">
          {state === "open" ? (
            <>
              {capabilities.close_reason ? (
                <ChipSelect
                  label={t("detail.closeReason")}
                  value={closeReason}
                  options={[
                    { value: "completed", label: t("detail.reasons.completed") },
                    { value: "not_planned", label: t("detail.reasons.not_planned") },
                    { value: "duplicate", label: t("detail.reasons.duplicate") },
                  ]}
                  onChange={(value) => setCloseReason(value as CloseReason)}
                />
              ) : null}
              {capabilities.close_reason && closeReason === "duplicate" ? (
                <input
                  className="q-issue-duplicate"
                  aria-label={t("detail.duplicateLabel")}
                  inputMode="numeric"
                  placeholder={t("detail.duplicatePlaceholder")}
                  value={duplicateNumber}
                  onChange={(event) => setDuplicateNumber(event.target.value)}
                />
              ) : null}
            </>
          ) : null}
          {/* One button for both, so the focus stays when the other word comes. */}
          <ActButton
            className="q-btn secondary"
            disabled={busy || !fresh || (state === "open" && duplicateInvalid)}
            title={state === "open" && duplicateInvalid ? t("detail.duplicateMissing") : undefined}
            {...hold.button(JSON.stringify([state, state === "open" ? closeChange() : null]), {
              onClick: () => void update(state === "open" ? closeChange() : { state: "open" }),
            })}
          >
            <SwapLabel
              on={state === "open" ? 0 : 1}
              labels={[t("detail.close"), t("detail.reopen")]}
            />
          </ActButton>
        </div>
      ) : null}
      {linkedPrs.length > 0 || linearPrs.length > 0 ? (
        <section className="q-issues-section">
          <h3>{t("detail.linkedPrs")}</h3>
          {linkedPrs.map((pr) => (
            <a
              key={pr.web_url}
              className="q-issue-pr"
              href={pr.web_url}
              target="_blank"
              rel="noopener noreferrer"
            >
              <span>#{pr.number}</span>
              <span>{pr.title}</span>
              {pr.state ? <span className="q-faint">{pr.state}</span> : null}
            </a>
          ))}
          {linearPrs.map((pr) => (
            <a
              key={pr.url}
              className="q-issue-pr"
              href={pr.url}
              target="_blank"
              rel="noopener noreferrer"
            >
              <span>{pr.title}</span>
              {pr.state ? <span className="q-faint">{pr.state}</span> : null}
            </a>
          ))}
        </section>
      ) : null}
      <section className="q-issues-section">
        <h3>
          <MessageSquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />{" "}
          {t("detail.comments")}
        </h3>
        {commentsFor.length === 0 ? <p className="q-faint">{t("detail.noComments")}</p> : null}
        {commentsFor.map((item) =>
          "comment_id" in item ? (
            <div key={item.comment_id} className="q-issue-comment">
              <header>
                <b>{item.author || t("detail.someone")}</b>
                <span className="q-faint">{relativeIssueAge(item.created_at)}</span>
              </header>
              <ForgeMarkdown text={item.body} />
            </div>
          ) : (
            <div key={item.id} className="q-issue-comment">
              <header>
                <b>{item.author || t("detail.someone")}</b>
                <span className="q-faint">{relativeIssueAge(item.created_at)}</span>
              </header>
              <ForgeMarkdown text={item.body} />
            </div>
          ),
        )}
        {moreComments ? (
          <LoadingState label={t("common:loading")}>
            <CommentSkeleton />
          </LoadingState>
        ) : null}
        {(forge ? commentsCursor : linearCommentsCursor) ? (
          <ActButton
            className="q-btn ghost"
            busy={moreComments}
            disabled={busy || !fresh}
            onClick={() => void (forge ? loadMoreComments() : loadMoreLinearComments())}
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
              onChange={(event) => draft.write(event.target.value)}
            />
            <ActButton
              className="q-btn secondary"
              busy={busy}
              disabled={!fresh || !comment.trim()}
              onClick={() => void postComment()}
            >
              <SwapLabel on={busy ? 1 : 0} labels={[t("detail.comment"), t("detail.sending")]} />
            </ActButton>
          </div>
        ) : null}
      </section>
    </article>
  );
}
