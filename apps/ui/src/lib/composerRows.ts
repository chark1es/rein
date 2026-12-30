/**
 * The rows each composer menu shows, and what choosing one does (ADR-119).
 *
 * Pure, so the merge and filter rules are tested without a DOM:
 *
 * - `@` mentions files, then threads, projects and models. Every word of the
 *   query must appear in a thread, project or model, so typing a path never
 *   fills the list with loosely matching titles.
 * - `/` lists rein's own actions, then the harness's commands, then its
 *   skills, each filtered as typed. Only what the harness reported is there.
 * - `#` lists the workspace's open pull requests.
 */
import type { ComposerEntityKind, ComposerMenuRow } from "@/components/thread/ComposerMenu";
import type { ForgePrSummary, HarnessCommand, Project, ThreadSummary } from "@/gen";
import type { ComposerCommand } from "@/lib/composerCommands";
import {
  type ComposerTrigger,
  commandScore,
  fileReference,
  keepPlaces,
  mentionQuery,
  rankCommands,
  rankEntities,
  rankFilePaths,
} from "@/lib/composerMenu";
import type { ComposerReference } from "@/lib/composerReferences";
import { fold } from "@/lib/palette";

/** A model the `@` menu can mention. */
export type MentionModel = { id: string; label: string; owner: string };

export type ComposerRowSources = {
  files: readonly string[];
  threads: readonly ThreadSummary[];
  projects: readonly Project[];
  models: readonly MentionModel[];
  actions: readonly ComposerCommand[];
  harnessCommands: readonly HarnessCommand[];
  /** rein's own slash commands (`/goal`, ADR-144), listed with its actions. */
  reinCommands?: readonly HarnessCommand[];
  pulls: readonly ForgePrSummary[];
};

/** Group headings, in the person's language. */
export type ComposerRowLabels = {
  files: string;
  threads: string;
  projects: string;
  models: string;
  actions: string;
  commands: string;
  skills: string;
  untitled: string;
  /** "{project} · {harness}" under a thread. */
  threadHint: (thread: ThreadSummary) => string;
};

/** What choosing a row does. */
export type ComposerPick =
  | { type: "insert"; text: string }
  | { type: "run"; command: ComposerCommand }
  | { type: "reference"; reference: ComposerReference };

export type ComposerRow = { row: ComposerMenuRow; pick: ComposerPick };

/** The files listed as the person began choosing, which stay where they are. */
export type HeldFiles = {
  paths: readonly string[];
  /** The highlight is on a row under the files, so none may join them. */
  closed: boolean;
};

/**
 * What `rows` hold still while the highlight is on the row at `index`. It is
 * `before` itself when nothing changed, so a move ranks and draws nothing again.
 */
export function holdFiles(
  rows: readonly ComposerRow[],
  index: number,
  before?: HeldFiles,
): HeldFiles {
  const paths = rows.flatMap(({ row }) => (row.kind === "file" ? [row.path] : []));
  const row = rows[index]?.row;
  const closed = row !== undefined && row.kind !== "file";
  const same =
    before?.closed === closed &&
    before.paths.length === paths.length &&
    before.paths.every((path, at) => path === paths[at]);
  return same ? before : { paths, closed };
}

/** Most files shown while other mentions match too, so those stay in view. */
export const FILES_WITH_OTHERS = 12;
export const MAX_FILES = 50;
export const MAX_ENTITIES = 5;
/** With nothing typed, a few recent threads and projects follow the files. */
export const EMPTY_QUERY_ENTITIES = 3;
export const EMPTY_QUERY_FILES = 8;
export const MAX_PULLS = 30;

function folderName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function entityRow(
  entity: ComposerEntityKind,
  id: string,
  label: string,
  group: string,
  extra: { hint?: string; detail?: string } = {},
): ComposerMenuRow {
  return {
    kind: "entity",
    entity,
    id: `${entity}:${id}`,
    label,
    group,
    ...(extra.hint ? { hint: extra.hint } : {}),
    ...(extra.detail ? { detail: extra.detail } : {}),
  };
}

/** Headings appear only when the menu holds more than one group. */
function withHeadings(rows: ComposerRow[]): ComposerRow[] {
  const groups = new Set(rows.map((entry) => entry.row.group));
  if (groups.size > 1) return rows;
  return rows.map(({ row, pick }) => {
    const { group: _group, ...rest } = row;
    return { row: rest as ComposerMenuRow, pick };
  });
}

/**
 * Whether a mention typed as `query`, a space in it, is still a name's: a
 * file's from the start of a folder or file name on, or the start of a
 * thread's, project's or model's.
 */
export function mentionGoesOn(query: string, sources: ComposerRowSources): boolean {
  const needle = fold(mentionQuery(query));
  const starts = (name: string) => fold(name).startsWith(needle);
  return (
    sources.files.some((path) => `/${fold(path)}`.includes(`/${needle}`)) ||
    sources.threads.some((thread) => starts(thread.title)) ||
    sources.projects.some((project) => starts(project.name || folderName(project.path))) ||
    sources.models.some((model) => starts(model.label))
  );
}

function mentionRows(
  typed: string,
  sources: ComposerRowSources,
  labels: ComposerRowLabels,
  held: HeldFiles | null,
): ComposerRow[] {
  const query = mentionQuery(typed);
  const empty = query.trim().length === 0;
  const entityLimit = empty ? EMPTY_QUERY_ENTITIES : MAX_ENTITIES;
  const threads = rankEntities(
    sources.threads.map((thread) => ({
      thread,
      label: thread.title || labels.untitled,
      keywords: `${folderName(thread.workspace_path)} ${thread.harness}`,
    })),
    query,
    entityLimit,
  );
  const projects = rankEntities(
    sources.projects.map((project) => ({
      project,
      label: project.name || folderName(project.path),
      keywords: project.path,
    })),
    query,
    entityLimit,
  );
  // A model is something one asks for by name: none until a word is typed.
  const models = empty
    ? []
    : rankEntities(
        sources.models.map((model) => ({ model, label: model.label, keywords: model.id })),
        query,
        MAX_ENTITIES,
      );
  const others = threads.length + projects.length + models.length;
  const fileLimit = empty ? EMPTY_QUERY_FILES : others > 0 ? FILES_WITH_OTHERS : MAX_FILES;
  const files = held?.closed
    ? held.paths
    : held
      ? keepPlaces(held.paths, rankFilePaths(sources.files, query, fileLimit), fileLimit)
      : rankFilePaths(sources.files, query, fileLimit);

  const rows: ComposerRow[] = files.map((path) => ({
    row: { kind: "file", id: path, path, group: labels.files },
    pick: { type: "insert", text: fileReference(path) },
  }));
  for (const { thread, label } of threads) {
    rows.push({
      row: entityRow("thread", thread.thread_id, label, labels.threads, {
        hint: labels.threadHint(thread),
      }),
      pick: {
        type: "reference",
        reference: {
          kind: "thread",
          threadId: thread.thread_id,
          host: thread.host,
          title: label,
        },
      },
    });
  }
  for (const { project, label } of projects) {
    rows.push({
      row: entityRow("project", project.id, label, labels.projects, { hint: project.path }),
      pick: { type: "insert", text: fileReference(project.path) },
    });
  }
  for (const { model } of models) {
    rows.push({
      row: entityRow("model", `${model.owner}:${model.id}`, model.label, labels.models, {
        hint: model.owner,
      }),
      pick: { type: "insert", text: model.id },
    });
  }
  return withHeadings(rows);
}

function commandRows(
  query: string,
  sources: ComposerRowSources,
  labels: ComposerRowLabels,
): ComposerRow[] {
  const actionRows: ComposerRow[] = rankCommands(sources.actions, query).map((command) => ({
    row: {
      kind: "command",
      id: command.id,
      label: command.label,
      ...(command.hint ? { hint: command.hint } : {}),
      icon: command.icon,
      group: labels.actions,
    },
    pick: { type: "run", command },
  }));
  const searchableOf = (commands: readonly HarnessCommand[]) =>
    commands.map((command) => ({
      command,
      label: command.invocation,
      keywords: command.name,
      ...(command.description ? { hint: command.description } : {}),
    }));
  // rein's own slash commands sit with its actions: they are rein's, not the
  // harness's, whatever harness the thread runs.
  const reinSearchable = searchableOf(sources.reinCommands ?? []);
  const reinRows: ComposerRow[] = rankCommands(reinSearchable, query).map(({ command }) => ({
    row: entityRow("slash", command.invocation, command.invocation, labels.actions, {
      ...(command.description ? { hint: command.description } : {}),
      ...(command.argument_hint ? { detail: command.argument_hint } : {}),
    }),
    pick: { type: "insert", text: command.invocation },
  }));
  const ranked = rankCommands(searchableOf(sources.harnessCommands), query);
  const groups: Array<{ rows: ComposerRow[]; best: number }> = [
    {
      rows: [...reinRows, ...actionRows],
      best: Math.max(
        ...sources.actions.map((action) => commandScore(action, query) ?? Number.NEGATIVE_INFINITY),
        ...reinSearchable.map((item) => commandScore(item, query) ?? Number.NEGATIVE_INFINITY),
      ),
    },
  ];
  for (const kind of ["command", "skill"] as const) {
    const rows: ComposerRow[] = [];
    let best = Number.NEGATIVE_INFINITY;
    for (const item of ranked) {
      const { command } = item;
      if (command.kind !== kind) continue;
      best = Math.max(best, commandScore(item, query) ?? Number.NEGATIVE_INFINITY);
      rows.push({
        row: entityRow(
          kind === "command" ? "slash" : "skill",
          command.invocation,
          command.invocation,
          kind === "command" ? labels.commands : labels.skills,
          {
            ...(command.description ? { hint: command.description } : {}),
            ...(command.argument_hint ? { detail: command.argument_hint } : {}),
          },
        ),
        pick: { type: "insert", text: command.invocation },
      });
    }
    groups.push({ rows, best });
  }
  // With a query, the group holding the best match comes first, so the
  // highlighted row is the one most like what was typed; with none, rein's
  // actions, then commands, then skills. The sort is stable.
  if (query.trim().length > 0) groups.sort((left, right) => right.best - left.best);
  return withHeadings(groups.flatMap((group) => group.rows));
}

function pullRows(query: string, sources: ComposerRowSources): ComposerRow[] {
  const ranked = rankEntities(
    sources.pulls.map((pr) => ({
      pr,
      label: `#${pr.number} ${pr.title}`,
      keywords: `${pr.head_branch} ${pr.author}`,
    })),
    query,
    MAX_PULLS,
  );
  return ranked.map(({ pr, label }) => ({
    row: entityRow("pr", `${pr.repo.owner}/${pr.repo.repo}#${pr.number}`, label, "", {
      hint: pr.head_branch,
    }),
    pick: {
      type: "reference",
      reference: {
        kind: "pr",
        number: pr.number,
        title: pr.title,
        url: pr.web_url,
        repo: `${pr.repo.owner}/${pr.repo.repo}`,
      },
    },
  }));
}

/**
 * The rows for the menu `trigger` opened, ranked for its query. `held` are the
 * files that keep their places while the person chooses.
 */
export function composerRows(
  trigger: ComposerTrigger,
  sources: ComposerRowSources,
  labels: ComposerRowLabels,
  held: HeldFiles | null = null,
): ComposerRow[] {
  switch (trigger.kind) {
    case "file":
      return mentionRows(trigger.query, sources, labels, held);
    case "command":
      return commandRows(trigger.query, sources, labels);
    case "pr":
      return pullRows(trigger.query, sources);
  }
}
