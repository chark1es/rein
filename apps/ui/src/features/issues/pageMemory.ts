import { type Owner, sameOwner } from "@/features/forge/pageMemory";
import { Recent } from "@/features/forge/recent";
import type {
  ForgeAccount,
  ForgeCapabilities,
  ForgeCapabilityEntry,
  ForgeIssue,
  ForgeIssueCapabilities,
  ForgeIssueComment,
  ForgeIssueFilter,
  ForgeRepoRef,
  JiraIssue,
  LinearAccount,
  LinearIssue,
  LinearProjectTeam,
  SavedIssueFilter,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import type { JiraOverview } from "./jira";
import type { IssueRow, TrackerGroup } from "./store";

export type Source =
  | {
      kind: "forge";
      accountId: string;
      repo: ForgeRepoRef;
      /** How many pages were read; 0 before the first. */
      page: number;
      hasMore: boolean;
    }
  | {
      kind: "linear";
      accountId: string;
      projectId: string;
      /** The team the project's issues belong to; part of the listing's identity. */
      teamId: string;
      page: number;
      cursor: string | null;
      hasMore: boolean;
    }
  | {
      kind: "jira";
      accountId: string;
      projectId: string;
      /** The Jira project the issues belong to; part of the listing's identity. */
      jiraProjectId: string;
      page: number;
      cursor: string | null;
      hasMore: boolean;
    };

export type Group = TrackerGroup & {
  sources: Source[];
  capabilities: ForgeIssueCapabilities;
  /** The listing generation this group's rows came from. */
  generation: number;
  /** The one read that put these rows here: a page asked for before it is not added to them. */
  listing: number;
};

/** The generation of groups from an earlier visit: no listing of this one has it. */
export const REMEMBERED = -1;

/** Who can read what, as the computer said it last. */
export type TrackerAccess = {
  accounts: ForgeAccount[];
  known: boolean;
  forge: ForgeCapabilityEntry[];
  linear: ForgeCapabilities | null;
  linearAccounts: LinearAccount[];
  mappings: LinearProjectTeam[];
  jira: JiraOverview | null;
};

/** What an issue's pane had on screen. */
export type IssueMemory = {
  forge?: ForgeIssue;
  linear?: LinearIssue;
  jira?: JiraIssue;
  comments: ForgeIssueComment[];
  readOnly: boolean;
};

const MAX_DETAILS = 20;
/** Rows kept per tracker; the pages past them are read again anyway. */
const MAX_ROWS = 300;

const NO_ACCESS: TrackerAccess = {
  accounts: [],
  known: false,
  forge: [],
  linear: null,
  linearAccounts: [],
  mappings: [],
  jira: null,
};

/**
 * What the Issues page last read through one computer (ADR-298). It is drawn
 * while the same is read again, offers no action, and lives in memory only.
 */
export class IssuesMemory {
  access = NO_ACCESS;
  repos: Record<string, ForgeRepoRef> = {};
  savedFilters: SavedIssueFilter[] | null = null;
  filter: ForgeIssueFilter = "open";
  search = "";
  /** The rows of `filter` and `search`. */
  groups: Group[] = [];
  /** How far the list was scrolled. */
  top = 0;
  /** The issue on screen, for a layout that mounts the page again. */
  open: { row: IssueRow; capabilities: ForgeIssueCapabilities; reading: boolean } | null = null;
  readonly details = new Recent<IssueMemory>(MAX_DETAILS);

  constructor(public owner: Owner) {}

  /** Takes what was just read; true when an account or what it may do changed. */
  keepAccess(next: TrackerAccess): boolean {
    const before = this.access;
    this.access = next;
    if (before === NO_ACCESS || JSON.stringify(before) === JSON.stringify(next)) return false;
    this.forgetRead();
    return true;
  }

  keepGroups(groups: Group[]): void {
    this.groups = groups.map((group) => ({
      ...group,
      rows: group.rows.slice(0, MAX_ROWS),
      loading: false,
      error: null,
      generation: REMEMBERED,
    }));
  }

  forgetRead(): void {
    this.groups = [];
    this.details.clear();
  }
}

// By client, as the Pull requests page's (`features/forge/pageMemory.ts`).
let memories = new WeakMap<ReinClient, IssuesMemory>();

/** What was read through `client`; another `owner` than before starts empty. */
export function issuesMemory(client: ReinClient, owner: Owner): IssuesMemory {
  const known = memories.get(client);
  if (known && sameOwner(known.owner, owner)) {
    if (owner.host !== null) known.owner = owner;
    return known;
  }
  const memory = new IssuesMemory(owner);
  memories.set(client, memory);
  return memory;
}

/** Test hook. */
export function resetIssuesMemory(): void {
  memories = new WeakMap();
}
