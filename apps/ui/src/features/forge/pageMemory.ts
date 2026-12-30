import type {
  ForgeChecks,
  ForgeCommentPage,
  ForgeCommits,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgePrSummary,
  ForgePullRequest,
  ForgeRepoRef,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { draftPlace } from "./commentDrafts";
import type { PrList, PrRefine } from "./list/listView";
import { ReadAhead } from "./readAhead";
import { Recent } from "./recent";
import type { Access } from "./route/account";
import { repoKey } from "./route/choice";
import type { WorkspaceRemotes } from "./route/useWorkspaceRemotes";

/**
 * Whose memory it is: the key of the computer in front, null for none, its
 * daemon's own host id, null until the daemon said it, and the computer the
 * connection is with (`clientOwner`), null while nothing says.
 */
export type Owner = { machine: string | null; host: string | null; computer?: string | null };

/** Whether both are the same computer. What is not known yet decides nothing. */
export function sameOwner(a: Owner, b: Owner): boolean {
  const agree = (x: string | null = null, y: string | null = null) =>
    x === null || y === null || x === y;
  return a.machine === b.machine && agree(a.host, b.host) && agree(a.computer, b.computer);
}

/** What `next` says of the same computer, and what only `before` said. */
export function noteOwner(before: Owner | null, next: Owner): Owner {
  return {
    machine: next.machine,
    host: next.host ?? before?.host ?? null,
    computer: next.computer ?? before?.computer ?? null,
  };
}

/** Names one list: the account that reads it, its repository, and which rows. */
export function listKey(account: string | null, repo: string, rows: readonly unknown[]): string {
  return JSON.stringify([account, repo, ...rows]);
}

/** The loaded pages of one list. */
export type ListMemory = { prs: ForgePrSummary[]; pages: number; hasMore: boolean };

/** The changed files loaded so far, with the last page's own fields. */
export type DiffMemory = { page: ForgeDiffPage; files: ForgeFileDiff[] };

/** What one pull request's page had on screen. */
export type DetailMemory = {
  pr: ForgePullRequest;
  comments: ForgeCommentPage | null;
  checks: ForgeChecks | null;
  commits: ForgeCommits | null;
  diff: DiffMemory | null;
};

/** What an account may be refused by itself, without the pull request. */
export type PrKeptPart = "comments" | "checks" | "commits" | "diff";

export type PrTab = "conversation" | "guide" | "commits" | "checks" | "artifacts" | "files";

const MAX_LISTS = 12;
export const MAX_ROWS = 500;
export const MAX_DETAILS = 20;
/** Characters of patches kept over all pull requests: most of what a page weighs. */
export const MAX_PATCH_CHARS = 3_000_000;

/**
 * What the Pull requests page last read through one computer (ADR-298). It is
 * drawn while the same is read again, says nothing about what can be done now,
 * and lives in memory only.
 */
export class PrMemory {
  /**
   * Counts how often what was read stopped counting: access was refused, or an
   * account may do something else. A read from before is not current after it,
   * on whichever page or layout it was made.
   */
  era = 0;
  /** The era that began when all of it was forgotten, or what one account read in one repository. */
  private forgottenAt = 0;
  private readonly refusedAt = new Map<string, number>();
  /**
   * The pull request pages on screen: told of a part that was refused to a page that
   * was left, since what they show may have come from the copy that goes now.
   */
  readonly onLatePart = new Set<(place: string, part: PrKeptPart) => void>();
  /**
   * The Pull requests pages on screen: told when a read of a page that was left ended
   * the era. Their own reads count no more then, and begin again.
   */
  readonly onLateEra = new Set<() => void>();
  access: Access | null = null;
  remotes: WorkspaceRemotes = new Map();
  repo: ForgeRepoRef | null = null;
  /** The default branch of `of`: a repository as one account on one computer sees it. */
  base: { of: string; branch: string | null } | null = null;
  list: PrList = "open";
  refine: PrRefine | null = null;
  /** How far one list was scrolled. */
  place: { list: string; top: number } | null = null;
  /** The pull request on screen, for a layout that mounts the page again. */
  open: { summary: ForgePrSummary | null; number: number; tab: PrTab } | null = null;
  readonly lists = new Recent<ListMemory>(MAX_LISTS);
  readonly ahead = new ReadAhead<ForgePullRequest>();
  private readonly details = new Recent<DetailMemory>(MAX_DETAILS);

  /** Null while only a computer that is not in front was read through this client. */
  constructor(public owner: Owner | null) {}

  /**
   * Takes the accounts just read. The ones known before are returned when
   * nothing changed, so nothing is read again; otherwise what an account saw
   * goes, since it may not be allowed to see it now.
   */
  keepAccess({ accounts, capabilities }: Access): Access {
    if (this.access && JSON.stringify(this.access) === JSON.stringify({ accounts, capabilities })) {
      return this.access;
    }
    if (this.access) this.forgetRead();
    this.access = { accounts, capabilities };
    return this.access;
  }

  keepList(key: string, { prs, pages, hasMore }: ListMemory): void {
    this.lists.set(
      key,
      prs.length <= MAX_ROWS
        ? { prs, pages, hasMore }
        : {
            prs: prs.slice(0, MAX_ROWS),
            pages: Math.max(1, Math.floor((pages * MAX_ROWS) / prs.length)),
            hasMore: true,
          },
    );
  }

  detail(place: string): DetailMemory | null {
    return this.details.get(place) ?? null;
  }

  keepDetail(place: string, detail: DetailMemory): void {
    this.details.set(place, detail);
    let left = MAX_PATCH_CHARS;
    for (const [, kept] of this.details.newest()) {
      if (!kept.diff) continue;
      left -= kept.diff.files.reduce((sum, file) => sum + (file.patch?.length ?? 0), 0);
      if (left < 0) kept.diff = null;
    }
  }

  /** The forge refused one part of it: what was kept of that goes, whichever page asked. */
  forgetPart(place: string, part: PrKeptPart): void {
    const kept = this.details.get(place);
    if (kept) kept[part] = null;
  }

  /** The same for a page that was left by then. */
  forgetLatePart(place: string, part: PrKeptPart): void {
    this.forgetPart(place, part);
    for (const tell of [...this.onLatePart]) tell(place, part);
  }

  forgetDetail(place: string): void {
    this.details.delete(place);
    this.ahead.forget(place);
  }

  /**
   * The forge refused `account` in `repo` (see `repoKey`): what it read there
   * goes, whichever read said so, and with it the reads on their way.
   */
  forgetRepo(account: string | null, repo: ForgeRepoRef): void {
    this.era += 1;
    this.refusedAt.set(JSON.stringify([account, repoKey(repo)]), this.era);
    const mine = JSON.stringify([account, repoKey(repo)]).slice(0, -1);
    this.lists.drop((key) => key.startsWith(`${mine},`));
    this.details.drop((key) => {
      const [, ...at] = JSON.parse(key) as unknown[];
      const here = draftPlace(account ?? "", "pull", repo, 0).slice(0, -1);
      return here.every((part, index) => part === at[index]);
    });
    this.ahead.clear();
  }

  /**
   * A refusal that nobody waits for any more: the page was left, or asks for
   * something else by now. What another visit starts with goes all the same. False
   * when that was forgotten since the read was asked for, in `era`; a refusal in
   * another repository says nothing about this one.
   */
  forgetLate(era: number, account: string | null, repo: ForgeRepoRef): boolean {
    const refused = this.refusedAt.get(JSON.stringify([account, repoKey(repo)])) ?? 0;
    if (Math.max(refused, this.forgottenAt) > era) return false;
    this.forgetRepo(account, repo);
    this.tellLateEra();
    return true;
  }

  /** The same for the accounts themselves: this device may not read them any more. */
  forgetLateAccess(era: number): void {
    if (this.forgottenAt > era) return;
    this.forgetAccess();
    this.tellLateEra();
  }

  /** The accounts are not to be read any more, so neither what they read. */
  forgetAccess(): void {
    this.forgetRead();
    this.access = null;
  }

  private tellLateEra(): void {
    for (const tell of [...this.onLateEra]) tell();
  }

  /** Everything an account read: rows, pull requests and reads on their way. */
  forgetRead(): void {
    this.era += 1;
    this.forgottenAt = this.era;
    this.lists.clear();
    this.details.clear();
    this.ahead.clear();
  }
}

// By client: a sign-in, a pairing or another computer in front has a client of
// its own, and what an old one read goes with it.
let memories = new WeakMap<ReinClient, PrMemory>();

/**
 * What was read through `client`. Another `owner` than before is another
 * computer, or another daemon at the same address: it starts empty. Without one
 * it is asked for the client alone.
 */
export function prMemory(client: ReinClient, owner: Owner | null = null): PrMemory {
  const known = memories.get(client);
  if (known && (!owner || !known.owner || sameOwner(known.owner, owner))) {
    if (owner) known.owner = noteOwner(known.owner, owner);
    return known;
  }
  const memory = new PrMemory(owner);
  memories.set(client, memory);
  return memory;
}

/** Test hook. */
export function resetPrMemory(): void {
  memories = new WeakMap();
}

/** The forge or the daemon says this may not be read, so nothing old is shown for it either. */
export function mayNotRead(cause: unknown): boolean {
  return ["unauthorized", "forbidden", "not_found"].includes(toProtoError(cause).code);
}
