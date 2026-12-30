import { useState, useSyncExternalStore } from "react";

import type { ForgeRepoRef } from "@/gen";
import { type FormDraft, formDrafts } from "@/lib/sideDrafts";
import type { PatchRow } from "../store";

/**
 * What is typed on a pull request and not finished: a comment on a line, a
 * change to a drafted one, and an edit of its title, description or a comment.
 *
 * It is kept with the other form drafts (ADR-260), under the account, the
 * pull request and the exact place it was typed for, so it outlives a folded
 * file, a tab, a refresh and a refusal. Only the person's own words and a
 * checksum of the line are kept, never the code. Replies and comments have a
 * store of their own (`commentDrafts.ts`), with the same rules.
 */
const LINES = "pr-line";
const EDITS = "pr-edit";

/** One pull request as one account sees it; the account comes first, so removing it finds all. */
export function prScope(
  accountId: string | null,
  repo: ForgeRepoRef,
  number: number | null,
): string[] {
  return [
    accountId ?? "",
    repo.base_url,
    `${repo.owner}/${repo.repo}`,
    ...(number === null ? [] : [String(number)]),
  ];
}

/** Tells whether a line still says the same (cyrb53); it is no secret, only short. */
export function linePrint(text: string): string {
  let a = 0xdeadbeef;
  let b = 0x41c6ce57;
  for (let at = 0; at < text.length; at += 1) {
    const code = text.charCodeAt(at);
    a = Math.imul(a ^ code, 2654435761);
    b = Math.imul(b ^ code, 1597334677);
  }
  a = Math.imul(a ^ (a >>> 16), 2246822507) ^ Math.imul(b ^ (b >>> 13), 3266489909);
  b = Math.imul(b ^ (b >>> 16), 2246822507) ^ Math.imul(a ^ (a >>> 13), 3266489909);
  return (4294967296 * (2097151 & b) + (a >>> 0)).toString(36);
}

export type LineAt = {
  path: string;
  /** The commit it was typed on. */
  head: string;
  oldLine: number | null;
  newLine: number | null;
};

/** What an entry says besides its text, to find its line again. */
export function aboutLine(at: LineAt, line: string): FormDraft {
  return {
    old: at.oldLine === null ? "" : String(at.oldLine),
    new: at.newLine === null ? "" : String(at.newLine),
    print: linePrint(line),
  };
}

/** A comment that is not in the review yet, or, with its id, a change to one that is. */
export const NEW = "new";

export function lineDraft(scope: readonly string[], at: LineAt, what: string = NEW): string[] {
  const side = at.newLine === null ? "old" : "new";
  return [LINES, ...scope, at.head, at.path, side, String(at.newLine ?? at.oldLine ?? ""), what];
}

export function editDraft(scope: readonly string[], subject: string, field: string): string[] {
  return [EDITS, ...scope, subject, field];
}

export type KeptLine = LineAt & { parts: string[]; what: string; print: string };

function keptLine(parts: string[], [head, path, , , what]: string[], value: FormDraft): KeptLine {
  const number = (text: string | undefined) => (text ? Number(text) : null);
  return {
    parts,
    head: head ?? "",
    path: path ?? "",
    what: what ?? NEW,
    oldLine: number(value.old),
    newLine: number(value.new),
    print: value.print ?? "",
  };
}

/** Unfinished line comments of a pull request, or, for a shorter scope, of a repository. */
export function keptLines(scope: readonly string[]): { line: KeptLine; text: string }[] {
  return formDrafts.list([LINES, ...scope]).map(({ rest, value }) => ({
    line: keptLine([LINES, ...scope, ...rest], rest.slice(-5), value),
    text: value.text ?? "",
  }));
}

export function keptEdits(
  scope: readonly string[],
): { parts: string[]; subject: string; text: string }[] {
  return formDrafts.list([EDITS, ...scope]).map(({ rest, value }) => ({
    parts: [EDITS, ...scope, ...rest],
    subject: rest.at(-2) ?? "",
    text: value.text ?? "",
  }));
}

/** Whether it was typed on this very row: the same numbers and the same code. */
export function isOnRow(line: KeptLine, row: PatchRow): boolean {
  return (
    row.kind !== "hunk" &&
    row.oldLine === line.oldLine &&
    row.newLine === line.newLine &&
    linePrint(row.text) === line.print
  );
}

/** Keeps the list and its entries until one comes or goes: typing alone changes nothing here. */
function lineList() {
  let key: string | null = null;
  let list: KeptLine[] = [];
  return (scope: readonly string[]): KeptLine[] => {
    const now = keptLines(scope).map(({ line }) => line);
    const next = JSON.stringify(now.map(({ parts, print }) => [parts, print]));
    if (next === key) return list;
    key = next;
    const known = new Map(list.map((line) => [JSON.stringify(line), line]));
    list = now.map((line) => known.get(JSON.stringify(line)) ?? line);
    return list;
  };
}

/** Where unfinished comments are on this pull request, without redrawing for each key. */
export function useKeptLines(scope: readonly string[]): KeptLine[] {
  const [select] = useState(lineList);
  const read = () => select(scope);
  return useSyncExternalStore(formDrafts.subscribe, read, read);
}

/** Drops an account's unfinished text: without the account nothing can post it. */
export function forgetKeptText(accountId: string): void {
  for (const form of [LINES, EDITS]) {
    for (const { rest } of formDrafts.list([form, accountId])) {
      formDrafts.write([form, accountId, ...rest], null);
    }
  }
}
