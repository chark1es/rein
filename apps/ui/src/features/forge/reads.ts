import type { ReinClient } from "@/lib/client/client";
import type { ForgeApi } from "./store";

/**
 * What a pull request's page has really read, and what may be done with it
 * (ADR-298). A part of the page is never shown without its stamp, and every
 * action asks {@link mayAct}, once to draw its button and again when it sends.
 */

/** Through what, and for whom, something was read. */
export type ReadSource = {
  client: ReinClient | null;
  account: string | null;
  /** The repository, or one pull request of it. */
  subject: string;
  /** Counts the refusals: what was asked for before one is not current after it. */
  era: number;
};

/** The change a part is about. Null is what the read did not say. */
export type Code = { head: string | null; base: string | null; baseSha: string | null };

export type ReadStamp = ReadSource &
  Code & {
    /** Which time the page asked for the commits there are now. */
    round: number;
    /** The forge's own head, where the page still shows an earlier one. */
    forgeHead?: string | null;
    /**
     * Of the header: commits something had named when it was asked for, and that it
     * did not name itself. A part that still names one is late, not ahead.
     */
    passed?: readonly string[];
    /**
     * Of the header: the forge did not give all the reviews, so nobody knows
     * whether an approval stands.
     */
    partialReviews?: boolean;
  };

/** A part of the page. Without a stamp it is remembered, and only to be looked at. */
export type Part<T> = { value: T | null; read: ReadStamp | null };

export const NOTHING: Part<never> = { value: null, read: null };
export const remembered = <T>(value: T | null | undefined): Part<T> => ({
  value: value ?? null,
  read: null,
});

export function sameSource(a: ReadSource, b: ReadSource): boolean {
  return (
    a.client !== null &&
    a.client === b.client &&
    a.account === b.account &&
    a.subject === b.subject &&
    a.era === b.era
  );
}

/** Some forges name a commit by its first characters. */
export function sameCommit(a: string | null, b: string | null): boolean {
  if (!a || !b) return false;
  const [short, long] = [a.toLowerCase(), b.toLowerCase()].sort((x, y) => x.length - y.length);
  return short !== undefined && short.length >= 6 && (long?.startsWith(short) ?? false);
}

/**
 * Whether both are the same commit onto the same base. A base that one does not
 * say is no difference, as most parts never say one; the changed files have
 * {@link sameDiff}. Nor are two reads of a forge that names no commit, where
 * nothing can be decided over one anyway.
 */
export function sameCode(a: Code, b: Code): boolean {
  const agree = (x: string | null, y: string | null) => x === null || y === null || x === y;
  const head = (a.head === null && b.head === null) || sameCommit(a.head, b.head);
  return head && agree(a.base, b.base) && agree(a.baseSha, b.baseSha);
}

/**
 * Whether changed files read as `a` are those of `b`. A base commit that one does
 * not name may be any: it is not the one the other names. The base branch can move
 * under a head that stays, and the files are others then.
 */
export function sameDiff(a: Code, b: Code): boolean {
  // A daemon that knows no such field leaves it out, which says as little as null.
  return sameCode(a, b) && a.base === b.base && (a.baseSha ?? null) === (b.baseSha ?? null);
}

export type PrPart =
  /** The pull request itself: everything needs it. */
  | "header"
  /** What the account can do. */
  | "actions"
  | "diff"
  | "checks"
  | "comments"
  /** What can be changed in the discussion. */
  | "tools"
  /** The thread it is handed to works in this repository. */
  | "thread"
  /** The folder a new thread starts in is a checkout of it. */
  | "folder";

/** Undefined: not on the page. Null: on it from memory, or from its row. */
export type PrReads = Partial<Record<PrPart, ReadStamp | null>>;

/** Parts that say something about one commit, so they have to be about the header's. */
const OF_CODE: ReadonlySet<PrPart> = new Set(["actions", "diff", "checks", "tools"]);
/** Parts that say by themselves which commit they are of, so the first news of a push. */
const NAMING: readonly PrPart[] = ["actions", "checks", "tools"];
/** Parts the computer in front answers for, whatever the page is routed through. */
const OF_FRONT: ReadonlySet<PrPart> = new Set(["thread", "folder"]);

type Rule = {
  /** What has to have been read. */
  read: readonly PrPart[];
  /** What must not disagree if it is on screen: a diff that did not load hides nothing. */
  shown?: readonly PrPart[];
  /** It decides over the commit on screen, so the page may not be on its way to another. */
  code?: boolean;
  /** It may rest on an approval, so every review has to have been read. */
  reviews?: boolean;
};

const RULES = {
  /** Close, reopen, mark ready, approve and request changes. */
  decide: { read: ["header", "actions"], shown: ["diff"], code: true },
  merge: { read: ["header", "actions"], shown: ["diff"], code: true, reviews: true },
  /** The header's menu, which reads what it offers by itself. */
  lifecycle: { read: ["header"], shown: ["diff"], code: true },
  /** What merges from there, now or later (`NEEDS_REVIEWS`), and a stack's merge. */
  mergeFromHeader: { read: ["header"], shown: ["diff"], code: true, reviews: true },
  stack: { read: ["header"], shown: ["diff"], code: true },
  /** A review with comments on lines. */
  review: { read: ["header", "tools"], shown: ["diff"], code: true },
  /** A drafted line comment, or a viewed mark: both are about the lines on screen. */
  lines: { read: ["header", "diff"], code: true },
  start: { read: ["header", "actions", "folder"], shown: ["diff"], code: true },
  resolve: { read: ["header", "actions", "comments"], code: true },
  rerun: { read: ["header", "checks"], code: true },
  comment: { read: ["header", "comments"] },
  reply: { read: ["header", "comments"] },
  /** Title, description, labels, reviewers and reactions to the pull request. */
  edit: { read: ["header", "tools"] },
  /** An edit, a reaction or a resolve in the conversation. */
  discuss: { read: ["header", "tools", "comments"] },
  hand: { read: ["header", "thread"] },
  handConversation: { read: ["header", "thread", "comments"] },
} as const satisfies Record<string, Rule>;

export type PrAct = keyof typeof RULES;
export const PR_ACTS = Object.keys(RULES) as PrAct[];

/**
 * What was captured when the person pressed. A write goes through its `api`,
 * which holds on to one client, and its answer counts only for its `from`.
 */
export type Press = { api: ForgeApi; from: ReadStamp };

/** The page as it is now: what every stamp is held against. */
export type PrNow = ReadSource & {
  front: ReinClient | null;
  round: number;
  /** The state may have changed and nobody has read it since. */
  doubt: boolean;
};

/**
 * A commit that one of `parts` names and the header knows nothing of: somebody
 * pushed since it was asked for. Reading the header again settles it, whatever
 * the answer is, so nothing waits for good on a part that is late.
 */
export function unknownHead(
  reads: PrReads,
  now: ReadSource,
  parts: readonly PrPart[] = NAMING,
): string | null {
  const { header } = reads;
  if (!header?.head) return null;
  const known = [header.head, header.forgeHead ?? null, ...(header.passed ?? [])];
  for (const part of parts) {
    const read = reads[part];
    if (!read?.head || !sameSource(read, now)) continue;
    if (!known.some((head) => sameCommit(head, read.head))) return read.head;
  }
  return null;
}

/** Whether the forge has, or some part of the page names, a newer commit than the header's. */
export function isBehind(reads: PrReads, now: ReadSource): boolean {
  const { header } = reads;
  if (!header?.head) return false;
  if (header.forgeHead && !sameCommit(header.forgeHead, header.head)) return true;
  return unknownHead(reads, now) !== null;
}

/**
 * Whether `act` may be done now: every part it needs was read through this
 * client, with this account, for this pull request. One that decides over a
 * commit also needs those parts to be of the header's commit and from the same
 * round, and no part of the page to name a newer commit: that is a push nobody
 * has looked at. One that merges also needs all the reviews: without them an
 * approval is neither there nor missing.
 */
export function mayAct(act: PrAct, reads: PrReads, now: PrNow): boolean {
  const rule: Rule = RULES[act];
  const { header } = reads;
  if (!header || !sameSource(header, now)) return false;
  if (rule.code && (now.doubt || header.round !== now.round || isBehind(reads, now))) return false;
  if (rule.reviews && header.partialReviews) return false;
  const agrees = (part: PrPart): boolean => {
    const read = reads[part];
    if (!read) return false;
    if (OF_FRONT.has(part)) return read.client !== null && read.client === now.front;
    if (!sameSource(read, now)) return false;
    const same = part === "diff" ? sameDiff : sameCode;
    return !rule.code || !OF_CODE.has(part) || (read.round === now.round && same(read, header));
  };
  return (
    rule.read.every(agrees) &&
    (rule.shown ?? []).every((part) => reads[part] === undefined || agrees(part))
  );
}
