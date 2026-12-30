import { describe, expect, it } from "vitest";

import type { ForgePrSummary, HarnessCommand, Project, ThreadSummary } from "@/gen";
import type { ComposerCommand } from "@/lib/composerCommands";
import type { ComposerTrigger } from "@/lib/composerMenu";
import {
  type ComposerRow,
  type ComposerRowLabels,
  type ComposerRowSources,
  composerRows,
  EMPTY_QUERY_FILES,
  FILES_WITH_OTHERS,
  holdFiles,
  mentionGoesOn,
} from "@/lib/composerRows";

const labels: ComposerRowLabels = {
  files: "Files",
  threads: "Threads",
  projects: "Projects",
  models: "Models",
  actions: "rein",
  commands: "Claude Code commands",
  skills: "Skills",
  untitled: "Untitled",
  threadHint: (thread) => thread.workspace_path,
};

function thread(id: string, title: string, workspace = "/code/api"): ThreadSummary {
  return {
    thread_id: id,
    host: "h",
    harness: "claude_code",
    title,
    workspace_path: workspace,
    last_activity: "2026-12-01T00:00:00Z",
  } as ThreadSummary;
}

function command(name: string, kind: "command" | "skill", sigil = "/"): HarnessCommand {
  return {
    name,
    kind,
    invocation: `${sigil}${name}`,
    description: `${name} description`,
    argument_hint: null,
  };
}

const action: ComposerCommand = {
  id: "panel.changes",
  label: "Open changes",
  hint: "Diff the files",
  keywords: "diff files review",
  icon: "changes",
  run: () => {},
};

function sources(overrides: Partial<ComposerRowSources> = {}): ComposerRowSources {
  return {
    files: [],
    threads: [],
    projects: [],
    models: [],
    actions: [],
    harnessCommands: [],
    pulls: [],
    ...overrides,
  };
}

const slash = (query: string): ComposerTrigger => ({
  kind: "command",
  query,
  start: 0,
  end: query.length + 1,
});
const at = (query: string): ComposerTrigger => ({
  kind: "file",
  query,
  start: 0,
  end: query.length + 1,
});

describe("files that come in while the person chooses (ADR-325)", () => {
  const listed = (rows: ComposerRow[]) => rows.map(({ row }) => row.id);
  const before = composerRows(
    at("main"),
    sources({ files: ["src/main.rs", "lib/main.rs"] }),
    labels,
  );
  const more = sources({ files: ["main.rs", "src/main.rs", "lib/main.rs"] });

  it("ranks a better match first until a row was chosen, and after the others then", () => {
    expect(listed(composerRows(at("main"), more, labels))[0]).toBe("main.rs");
    const held = holdFiles(before, 1);
    expect(listed(composerRows(at("main"), more, labels, held))).toEqual([
      ...listed(before),
      "main.rs",
    ]);
  });

  it("keeps a file that is chosen in place when it is gone from the list", () => {
    const held = holdFiles(before, 1);
    const fewer = sources({ files: [before[1]?.row.id ?? ""] });
    expect(listed(composerRows(at("main"), fewer, labels, held))).toEqual(listed(before));
  });

  it("adds nothing above a row under the files", () => {
    const projects = [{ id: "p1", host: "h", path: "/work/main", name: "main" }] as never;
    const rows = composerRows(at("main"), sources({ files: ["src/main.rs"], projects }), labels);
    const held = holdFiles(rows, 1);
    expect(held.closed).toBe(true);
    const files = ["main.rs", "src/main.rs"];
    expect(listed(composerRows(at("main"), sources({ files, projects }), labels, held))).toEqual(
      listed(rows),
    );
  });

  it("is the same hold for a move that changes nothing", () => {
    const held = holdFiles(before, 0);
    expect(holdFiles(before, 1, held)).toBe(held);
  });
});

describe("the / menu", () => {
  it("lists rein's actions, then the harness's commands, then its skills, under headings", () => {
    const rows = composerRows(
      slash(""),
      sources({
        actions: [action],
        harnessCommands: [
          command("notes", "skill"),
          command("compact", "command"),
          command("clear", "command"),
        ],
      }),
      labels,
    );
    expect(rows.map(({ row }) => [row.group, row.kind === "file" ? row.path : row.label])).toEqual([
      ["rein", "Open changes"],
      ["Claude Code commands", "/compact"],
      ["Claude Code commands", "/clear"],
      ["Skills", "/notes"],
    ]);
  });

  it("filters every group as the person types", () => {
    const rows = composerRows(
      slash("comp"),
      sources({
        actions: [action],
        harnessCommands: [command("compact", "command"), command("clear", "command")],
      }),
      labels,
    );
    expect(rows.map(({ row }) => (row.kind === "file" ? row.path : row.label))).toEqual([
      "/compact",
    ]);
    // One group left: no heading.
    expect(rows[0]?.row.group).toBeUndefined();
  });

  it("inserts the harness's own invocation, a Codex skill with its $", () => {
    const rows = composerRows(
      slash("rel"),
      sources({ harnessCommands: [command("release-notes", "skill", "$")] }),
      labels,
    );
    expect(rows[0]?.pick).toEqual({ type: "insert", text: "$release-notes" });
  });

  it("lists rein's /goal with rein's actions, not under the harness's commands (ADR-144)", () => {
    const rows = composerRows(
      slash(""),
      sources({
        actions: [action],
        reinCommands: [command("goal", "command")],
        harnessCommands: [command("compact", "command")],
      }),
      labels,
    );
    expect(rows.map(({ row }) => [row.group, row.kind === "file" ? row.path : row.label])).toEqual([
      ["rein", "/goal"],
      ["rein", "Open changes"],
      ["Claude Code commands", "/compact"],
    ]);
    expect(rows[0]?.pick).toEqual({ type: "insert", text: "/goal" });
  });

  it("lists nothing the harness did not report", () => {
    expect(composerRows(slash(""), sources(), labels)).toEqual([]);
  });

  it("runs a rein action rather than inserting it", () => {
    const rows = composerRows(slash("chan"), sources({ actions: [action] }), labels);
    expect(rows[0]?.pick).toEqual({ type: "run", command: action });
  });
});

describe("the @ menu", () => {
  it("needs every word of the query in a thread, so a path query shows files only", () => {
    const rows = composerRows(
      at("src/comp"),
      sources({
        files: ["apps/ui/src/components/Composer.tsx"],
        threads: [thread("t1", "Speed up the composer"), thread("t2", "Fix src build")],
      }),
      labels,
    );
    expect(rows.map(({ row }) => row.kind)).toEqual(["file"]);
  });

  it("offers a matching thread as a reference chip and a project as its folder", () => {
    const project = { id: "p1", host: "h", path: "/code/billing", name: "billing" } as Project;
    const rows = composerRows(
      at("bill"),
      sources({
        threads: [thread("t1", "Billing retries"), thread("t2", "Login page")],
        projects: [project],
      }),
      labels,
    );
    expect(rows.map(({ row }) => [row.group, row.kind === "file" ? row.path : row.label])).toEqual([
      ["Threads", "Billing retries"],
      ["Projects", "billing"],
    ]);
    expect(rows[0]?.pick).toEqual({
      type: "reference",
      reference: { kind: "thread", threadId: "t1", host: "h", title: "Billing retries" },
    });
    expect(rows[1]?.pick).toEqual({ type: "insert", text: "@/code/billing" });
  });

  it("keeps files first and caps them so the other matches stay in view", () => {
    const files = Array.from({ length: 40 }, (_, index) => `src/api/route${index}.ts`);
    const rows = composerRows(
      at("api"),
      sources({ files, threads: [thread("t1", "API errors")] }),
      labels,
    );
    expect(rows.filter(({ row }) => row.kind === "file")).toHaveLength(FILES_WITH_OTHERS);
    expect(rows.at(-1)?.row.kind).toBe("entity");
  });

  it("shows a few recent files and threads with nothing typed, and no models", () => {
    const files = Array.from({ length: 30 }, (_, index) => `f${index}.ts`);
    const rows = composerRows(
      at(""),
      sources({
        files,
        threads: [
          thread("t1", "One"),
          thread("t2", "Two"),
          thread("t3", "Three"),
          thread("t4", "4"),
        ],
        models: [{ id: "m-1", label: "Model One", owner: "Codex" }],
      }),
      labels,
    );
    expect(rows.filter(({ row }) => row.kind === "file")).toHaveLength(EMPTY_QUERY_FILES);
    expect(rows.filter(({ row }) => row.kind === "entity")).toHaveLength(3);
  });

  it("inserts a model's id once its name is typed", () => {
    const rows = composerRows(
      at("opus"),
      sources({ models: [{ id: "claude-opus-5-5", label: "Opus 5.5", owner: "Claude Code" }] }),
      labels,
    );
    expect(rows[0]?.pick).toEqual({ type: "insert", text: "claude-opus-5-5" });
  });
});

describe("the # menu", () => {
  it("finds a pull request by number or words and makes it a chip", () => {
    const pr = {
      repo: { forge: "github", base_url: "https://github.com", owner: "o", repo: "r" },
      number: 42,
      title: "Retry failed payments",
      head_branch: "retry-payments",
      author: "sam",
      web_url: "https://github.com/o/r/pull/42",
    } as ForgePrSummary;
    for (const query of ["42", "payments", "retry-pay"]) {
      const rows = composerRows(
        { kind: "pr", query, start: 0, end: 0 },
        sources({ pulls: [pr] }),
        labels,
      );
      expect(rows[0]?.pick).toEqual({
        type: "reference",
        reference: {
          kind: "pr",
          number: 42,
          title: "Retry failed payments",
          url: "https://github.com/o/r/pull/42",
          repo: "o/r",
        },
      });
    }
  });
});

describe("mentionGoesOn", () => {
  const known = sources({
    files: ["docs/Release Notes.md", "src/app.ts"],
    threads: [thread("t1", "Fix login on Safari")],
  });

  it("follows a file from the start of a folder or file name, and a title from its start", () => {
    expect(mentionGoesOn("docs/release n", known)).toBe(true);
    expect(mentionGoesOn("./docs/Release ", known)).toBe(true);
    expect(mentionGoesOn("Release Notes", known)).toBe(true);
    expect(mentionGoesOn("fix login", known)).toBe(true);
  });

  it("takes the prompt's own words for what they are", () => {
    expect(mentionGoesOn("src/app.ts and", known)).toBe(false);
    expect(mentionGoesOn("lease Notes", known)).toBe(false);
    expect(mentionGoesOn("login on", known)).toBe(false);
    expect(mentionGoesOn("docs/Release Notes.md ", known)).toBe(false);
  });
});
