/**
 * The mock daemon's `rein.json` (ADR-147), so demo mode and the screenshot
 * scenes show the actions menu, the review and Settings → Projects with a
 * realistic file. Two demo folders carry one; every other folder has none.
 */
import type {
  ProjectAction,
  ProjectActionRun,
  ProjectConfig,
  ProjectConfigDefaults,
  ProjectConfigOverrides,
  ProjectConfigView,
  ProjectSettingSource,
  ResolvedProjectSettings,
  WorktreeSubmodules,
} from "@/gen";

const REIN_ACTIONS: ProjectAction[] = [
  {
    name: "Setup",
    command: "bun install",
    icon: "configure",
    run_on_worktree_create: true,
    run_on_settle: false,
    stop_on_settle: false,
    blocks_first_turn: true,
  },
  {
    name: "Dev",
    command: "bun run --cwd apps/ui dev",
    icon: "play",
    run_on_worktree_create: false,
    run_on_settle: false,
    stop_on_settle: true,
    preview_url: "http://127.0.0.1:1420",
    auto_open_preview: true,
  },
  {
    name: "Test",
    command: "cargo test -p rein-daemon",
    icon: "test",
    run_on_worktree_create: false,
    run_on_settle: false,
    stop_on_settle: false,
  },
  {
    name: "Lint",
    command: "bun run --cwd apps/ui lint",
    icon: "lint",
    run_on_worktree_create: false,
    run_on_settle: false,
    stop_on_settle: false,
  },
  {
    name: "Clean",
    command: "cargo clean -p rein-daemon",
    icon: "build",
    run_on_worktree_create: false,
    run_on_settle: true,
    stop_on_settle: false,
  },
];

const FILES: Record<string, { config: ProjectConfig; hash: string }> = {
  "/home/you/code/rein": {
    config: {
      actions: REIN_ACTIONS,
      base_branch: "main",
      submodules: "top_level",
      worktree_create: "./scripts/new-worktree.sh",
      worktree_remove: "./scripts/drop-worktree.sh",
    },
    hash: "9f2c4e81a7d03b6e5c1f88a2d4b7e90c13a6f5d2e8b4c7a1093e6d5f2b8c4a71",
  },
  "/home/you/code/infra": {
    config: {
      icon: "assets/icon.svg",
      actions: [
        {
          name: "Plan",
          command: "terraform plan -out=tfplan",
          icon: "play",
          run_on_worktree_create: false,
          run_on_settle: false,
          stop_on_settle: false,
        },
        {
          name: "Validate",
          command: "terraform validate",
          icon: "lint",
          run_on_worktree_create: false,
          run_on_settle: false,
          stop_on_settle: false,
        },
      ],
      submodules: "none",
    },
    hash: "c4e9a1d7b02f63e8d5a1c9b47e0f2d6a83b5c1e7d9f04a26b8c3e5d1f7a90b24",
  },
  "/home/you/code/demo-app": {
    config: {
      actions: [
        {
          name: "Dev",
          command: "npm run dev",
          icon: "play",
          run_on_worktree_create: false,
          run_on_settle: false,
          stop_on_settle: true,
          preview_url: "http://localhost:5173",
        },
        {
          name: "Test",
          command: "npm test",
          icon: "test",
          run_on_worktree_create: false,
          run_on_settle: false,
          stop_on_settle: false,
        },
      ],
    },
    hash: "3b71d0c2e94a58f6b1d7c3e0a82f5946d1c7b3e9a0f64d2851c7e3b9a4d06f12",
  },
};

/** The output a demo run prints, by command. */
const OUTPUT: Record<string, string> = {
  "cargo test -p rein-daemon":
    "   Compiling rein-daemon v2.6.0\r\n    Finished `test` profile in 41.2s\r\n     Running unittests src/lib.rs\r\n\r\nrunning 2176 tests\r\n" +
    "test project_config::store::tests::approval_is_for_one_exact_content_and_a_change_asks_again ... ok\r\n" +
    "test result: ok. 2176 passed; 0 failed; 4 ignored\r\n",
  "bun run --cwd apps/ui dev":
    "$ vite\r\n\r\n  VITE v7.1.3  ready in 412 ms\r\n\r\n  ➜  Local:   http://127.0.0.1:1420/\r\n",
  "bun run --cwd apps/ui lint":
    "$ biome check --error-on-warnings .\r\nChecked 812 files in 1.4s. No fixes applied.\r\n",
  "bun install": "bun install v1.4.4\r\n\r\n339 packages installed [261.00ms]\r\n",
  "npm run dev": "> demo-app@0.1.0 dev\r\n> vite\r\n\r\n  ➜  Local:   http://localhost:5173/\r\n",
  "npm test": "> demo-app@0.1.0 test\r\n> vitest run\r\n\r\n Test Files  12 passed (12)\r\n",
};

export class MockProjectConfig {
  // infra was approved earlier and pins its own base branch, so Settings →
  // Projects shows each state; rein waits for its first review.
  private trusted = new Map<string, string>([
    ["/home/you/code/infra", FILES["/home/you/code/infra"]?.hash ?? ""],
  ]);
  /** The contents approved with their worktree commands (ADR-280). */
  private worktreeCommands = new Map<string, string>();
  private overrides = new Map<string, ProjectConfigOverrides>([
    ["/home/you/code/infra", { base_branch: "release" }],
  ]);
  private defaults: ProjectConfigDefaults = {};
  private runs: ProjectActionRun[] = [];
  private nextRun = 0;

  private projectOf(path: string): string {
    // A thread's worktree shares its repository's file and approval.
    const match = Object.keys(FILES).find(
      (root) => path === root || path.startsWith(`${root}-`) || path.startsWith(`${root}/`),
    );
    return match ?? path;
  }

  private resolve(project: string, file: ProjectConfig | undefined): ResolvedProjectSettings {
    const own = this.overrides.get(project) ?? {};
    const [base_branch, base_branch_source]: [string | undefined, ProjectSettingSource] =
      own.base_branch
        ? [own.base_branch, "project"]
        : file?.base_branch
          ? [file.base_branch, "file"]
          : [undefined, "default"];
    const [submodules, submodules_source]: [WorktreeSubmodules, ProjectSettingSource] =
      own.submodules
        ? [own.submodules, "project"]
        : this.defaults.submodules
          ? [this.defaults.submodules, "computer"]
          : file?.submodules
            ? [file.submodules, "file"]
            : ["recursive", "default"];
    return {
      ...(base_branch ? { base_branch } : {}),
      base_branch_source,
      submodules,
      submodules_source,
    };
  }

  view(host: string, path: string): ProjectConfigView {
    const project = this.projectOf(path);
    const file = FILES[project];
    const approved = this.trusted.get(project);
    return {
      host,
      path,
      project_path: project,
      config_path: `${path}/rein.json`,
      present: Boolean(file),
      ...(file ? { hash: file.hash, config: file.config } : {}),
      warnings:
        file && project === "/home/you/code/rein"
          ? [{ kind: "unknown_field", path: "scripts[1].keybinding" }]
          : [],
      ...(file
        ? {
            trust: approved === file.hash ? "trusted" : approved ? "changed" : "untrusted",
          }
        : {}),
      ...(approved ? { has_approvals: true } : {}),
      ...(file && this.worktreeCommands.get(project) === file.hash
        ? { worktree_commands_approved: true }
        : {}),
      overrides: this.overrides.get(project) ?? {},
      defaults: this.defaults,
      resolved: this.resolve(project, file?.config),
    };
  }

  /** Approves `hash`, or refuses when it is not the file's content. */
  trust(path: string, hash: string | null, worktreeCommands = false): "ok" | "changed" {
    const project = this.projectOf(path);
    if (hash === null) {
      this.trusted.delete(project);
      this.worktreeCommands.delete(project);
      return "ok";
    }
    if (FILES[project]?.hash !== hash) return "changed";
    this.trusted.set(project, hash);
    if (worktreeCommands) this.worktreeCommands.set(project, hash);
    return "ok";
  }

  setOverrides(path: string, overrides: ProjectConfigOverrides): void {
    this.overrides.set(this.projectOf(path), overrides);
  }

  getDefaults(): ProjectConfigDefaults {
    return this.defaults;
  }

  setDefaults(defaults: ProjectConfigDefaults): void {
    this.defaults = defaults;
  }

  /** The approved action named `name`, or why it may not run. */
  action(
    path: string,
    name: string,
    hash: string,
  ): { action: ProjectAction } | { refused: "forbidden" | "conflict" | "not_found" } {
    const project = this.projectOf(path);
    const file = FILES[project];
    if (!file) return { refused: "not_found" };
    if (file.hash !== hash) return { refused: "conflict" };
    if (this.trusted.get(project) !== hash) return { refused: "forbidden" };
    const action = file.config.actions.find((entry) => entry.name === name);
    return action ? { action } : { refused: "not_found" };
  }

  /** What a demo run of `command` prints. */
  output(command: string): string {
    return OUTPUT[command] ?? "";
  }

  record(run: Omit<ProjectActionRun, "run_id">): ProjectActionRun {
    this.nextRun += 1;
    const recorded = { ...run, run_id: `run_mock_${this.nextRun}` };
    this.runs.push(recorded);
    return recorded;
  }

  finish(runId: string, status: number, at: string): ProjectActionRun | null {
    const run = this.runs.find((entry) => entry.run_id === runId);
    if (!run) return null;
    run.exit = { status, signal: null, at };
    return run;
  }

  list(threadId: string | null): ProjectActionRun[] {
    return this.runs.filter((run) => threadId === null || run.thread_id === threadId);
  }
}
