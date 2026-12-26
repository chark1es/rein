import type {
  Event,
  ProtoError,
  ResponseBody,
  WorkflowAsk,
  WorkflowDefinition,
  WorkflowRequest,
  WorkflowRunDetail,
  WorkflowRunStatus,
  WorkflowStepRun,
} from "@/gen";

/**
 * The demo daemon's workflows (ADR-152): four definition files (one broken),
 * and runs in every interesting state. Starting, answering, cancelling and
 * retrying change them the way the daemon would. Labs → Workflows starts off,
 * as on a real computer.
 */

type MockHooks = {
  ok: (body: ResponseBody) => void;
  err: (code: ProtoError["code"], message: string, hint: string | null) => void;
  transient: (event: Event) => void;
};

const MINUTE = 60_000;
const DIR = "/home/you/.local/share/rein/workflows";

function iso(agoMs: number): string {
  return new Date(Date.now() - agoMs).toISOString();
}

const DEFINITIONS: WorkflowDefinition[] = [
  {
    name: "release",
    file: "release.toml",
    error: null,
    version: 3,
    title: "Release",
    description: "Run the tests, draft release notes with Claude Code, ask before tagging.",
    steps: [
      { id: "tests", kind: "shell", summary: "bun run test", conditional: false },
      {
        id: "notes",
        kind: "agent",
        summary: "claude_code · Write release notes for {{payload.tag}}",
        conditional: false,
      },
      { id: "ship", kind: "ask", summary: "Tag {{payload.tag}} and publish?", conditional: false },
      { id: "held", kind: "stop", summary: "Held back", conditional: true },
      {
        id: "tag",
        kind: "shell",
        summary: 'git tag "$TAG" && git push origin "$TAG"',
        conditional: false,
      },
    ],
    payload: [
      { name: "tag", label: "Version tag", required: true, multiline: false, default: null },
      {
        name: "note",
        label: "Note for the changelog",
        required: false,
        multiline: true,
        default: null,
      },
    ],
    schedule: null,
    next_run_at: null,
    webhook: false,
    concurrency: 1,
    active_runs: 1,
    queued_runs: 0,
  },
  {
    name: "triage",
    file: "triage.toml",
    error: null,
    version: 1,
    title: "Triage new issues",
    description: "Label and summarise issues opened since the last run.",
    steps: [
      {
        id: "fetch",
        kind: "shell",
        summary: "gh issue list --state open --json number,title",
        conditional: false,
      },
      {
        id: "label",
        kind: "agent",
        summary: "codex · Label each issue and write a one-line summary",
        conditional: false,
      },
    ],
    payload: [],
    schedule: "Daily at 09:30 (Europe/Berlin)",
    schedule_spec: { kind: "daily", time: "09:30" },
    schedule_timezone: "Europe/Berlin",
    next_run_at: iso(-14 * 60 * MINUTE),
    webhook: true,
    concurrency: 2,
    active_runs: 0,
    queued_runs: 0,
  },
  {
    name: "rollout",
    file: "rollout.toml",
    error: null,
    version: 1,
    title: "Roll out",
    description: "Deploy, wait until the site reports it is live, let it settle, then triage.",
    steps: [
      { id: "deploy", kind: "shell", summary: "./deploy.sh", conditional: false, attempts: 3 },
      { id: "live", kind: "signal", summary: "deploy.finished", conditional: false },
      { id: "settle", kind: "sleep", summary: "10m", conditional: false },
      { id: "after", kind: "workflow", summary: "triage", conditional: false },
    ],
    payload: [],
    schedule: null,
    next_run_at: null,
    webhook: false,
    concurrency: 1,
    active_runs: 1,
    queued_runs: 0,
  },
  {
    name: "deploy-docs",
    file: "deploy-docs.toml",
    error: "Line 9: unknown field `comand`, expected one of `id`, `kind`, `if`, `command`, …",
    version: 0,
    title: "deploy-docs",
    description: null,
    steps: [],
    payload: [],
    schedule: null,
    next_run_at: null,
    webhook: false,
    concurrency: 0,
    active_runs: 0,
    queued_runs: 0,
  },
];

function step(
  id: string,
  kind: WorkflowStepRun["kind"],
  summary: string,
  status: WorkflowStepRun["status"],
  extra: Partial<WorkflowStepRun> = {},
): WorkflowStepRun {
  return {
    id,
    kind,
    summary,
    status,
    output: null,
    exit_code: null,
    thread_id: null,
    error: null,
    started_at: null,
    finished_at: null,
    ...extra,
  };
}

const NOTES =
  "## rein 2.7.0\n\n- Workflows (Labs): multi-step runs from TOML files, resumed after a restart.\n- The new-thread screen opens on the last project you used.\n- Fixed a reconnect that could drop the newest message on a phone.";

function seedRuns(): WorkflowRunDetail[] {
  const waitingAsk: WorkflowAsk = {
    run_id: "wfr_demo_release",
    workflow: "release",
    workflow_title: "Release",
    step_id: "ship",
    title: "Tag v2.7.0 and publish?",
    body: NOTES,
    choices: ["Ship", "Hold"],
    asked_at: iso(4 * MINUTE),
  };
  return [
    {
      summary: {
        run_id: "wfr_demo_release",
        workflow: "release",
        title: "Release",
        version: 3,
        trigger: "manual",
        status: "waiting",
        current_step: "ship",
        detail: null,
        ask: waitingAsk,
        created_at: iso(11 * MINUTE),
        updated_at: iso(4 * MINUTE),
        finished_at: null,
      },
      payload: JSON.stringify({ tag: "v2.7.0" }, null, 2),
      steps: [
        step("tests", "shell", "bun run test", "succeeded", {
          output: " ✓ 1,284 tests passed (63 files)\n Duration 41.2s\n",
          exit_code: 0,
          started_at: iso(11 * MINUTE),
          finished_at: iso(10 * MINUTE),
        }),
        step(
          "notes",
          "agent",
          "claude_code · Write release notes for {{payload.tag}}",
          "succeeded",
          {
            output: NOTES,
            thread_id: "thr_a",
            started_at: iso(10 * MINUTE),
            finished_at: iso(4 * MINUTE),
          },
        ),
        step("ship", "ask", "Tag {{payload.tag}} and publish?", "waiting", {
          started_at: iso(4 * MINUTE),
        }),
        step("held", "stop", "Held back", "pending"),
        step("tag", "shell", 'git tag "$TAG" && git push origin "$TAG"', "pending"),
      ],
    },
    {
      summary: {
        run_id: "wfr_demo_rollout",
        workflow: "rollout",
        title: "Roll out",
        version: 1,
        trigger: "agent",
        status: "waiting",
        current_step: "live",
        detail: null,
        ask: null,
        created_at: iso(9 * MINUTE),
        updated_at: iso(6 * MINUTE),
        finished_at: null,
        subject: "app@v2.7.0",
        tags: ["app", "production"],
        signal: {
          step_id: "live",
          name: "deploy.finished",
          fields: [
            { name: "healthy", kind: "boolean", required: true },
            { name: "retries", kind: "integer", required: false },
            { name: "url", kind: "string", required: true },
          ],
          waiting_since: iso(6 * MINUTE),
          expires_at: iso(-54 * MINUTE),
        },
        wake_at: iso(-54 * MINUTE),
      },
      payload: "{}",
      steps: [
        step("deploy", "shell", "./deploy.sh", "succeeded", {
          output: "uploaded 214 files\n",
          exit_code: 0,
          attempt: 2,
          attempts: 3,
          started_at: iso(8 * MINUTE),
          finished_at: iso(6 * MINUTE),
        }),
        step("live", "signal", "deploy.finished", "waiting", {
          attempt: 1,
          started_at: iso(6 * MINUTE),
          wake_at: iso(-54 * MINUTE),
        }),
        step("settle", "sleep", "10m", "pending"),
        step("after", "workflow", "triage", "pending"),
      ],
    },
    {
      summary: {
        run_id: "wfr_demo_triage",
        workflow: "triage",
        title: "Triage new issues",
        version: 1,
        trigger: "schedule",
        status: "succeeded",
        current_step: null,
        detail: null,
        ask: null,
        created_at: iso(5 * 60 * MINUTE),
        updated_at: iso(5 * 60 * MINUTE - 3 * MINUTE),
        finished_at: iso(5 * 60 * MINUTE - 3 * MINUTE),
      },
      payload: "{}",
      steps: [
        step("fetch", "shell", "gh issue list --state open --json number,title", "succeeded", {
          output: '[{"number":412,"title":"Phone keeps old title after rename"}]',
          exit_code: 0,
          started_at: iso(5 * 60 * MINUTE),
          finished_at: iso(5 * 60 * MINUTE - 10_000),
        }),
        step(
          "label",
          "agent",
          "codex · Label each issue and write a one-line summary",
          "succeeded",
          {
            output:
              "#412 bug, phone: the rename event is not applied while the thread list is cached.",
            thread_id: "thr_c",
            started_at: iso(5 * 60 * MINUTE - 10_000),
            finished_at: iso(5 * 60 * MINUTE - 3 * MINUTE),
          },
        ),
      ],
    },
    {
      summary: {
        run_id: "wfr_demo_failed",
        workflow: "release",
        title: "Release",
        version: 2,
        trigger: "manual",
        status: "failed",
        current_step: "tests",
        detail:
          "Step `tests` failed: The daemon stopped while this command ran, so whether it finished is unknown. Retry runs it again.",
        ask: null,
        created_at: iso(26 * 60 * MINUTE),
        updated_at: iso(26 * 60 * MINUTE - 2 * MINUTE),
        finished_at: iso(26 * 60 * MINUTE - 2 * MINUTE),
      },
      payload: JSON.stringify({ tag: "v2.6.1" }, null, 2),
      steps: [
        step("tests", "shell", "bun run test", "interrupted", {
          error:
            "The daemon stopped while this command ran, so whether it finished is unknown. Retry runs it again.",
          started_at: iso(26 * 60 * MINUTE),
          finished_at: iso(26 * 60 * MINUTE - 2 * MINUTE),
        }),
        step("notes", "agent", "claude_code · Write release notes for {{payload.tag}}", "pending"),
        step("ship", "ask", "Tag {{payload.tag}} and publish?", "pending"),
        step("held", "stop", "Held back", "pending"),
        step("tag", "shell", 'git tag "$TAG" && git push origin "$TAG"', "pending"),
      ],
    },
  ];
}

export class MockWorkflows {
  private enabled = false;
  private runs: WorkflowRunDetail[] = seedRuns();
  private counter = 0;

  /** Turns the feature on, for the screenshot and demo scripts. */
  setEnabledForDemo(enabled: boolean): void {
    this.enabled = enabled;
  }

  private definitions(): WorkflowDefinition[] {
    return DEFINITIONS.map((definition) => {
      const mine = this.runs.filter((run) => run.summary.workflow === definition.name);
      return {
        ...definition,
        active_runs: mine.filter(
          (run) => run.summary.status === "running" || run.summary.status === "waiting",
        ).length,
        queued_runs: mine.filter((run) => run.summary.status === "queued").length,
      };
    });
  }

  private asks(): WorkflowAsk[] {
    return this.runs
      .map((run) => run.summary.ask)
      .filter((ask): ask is WorkflowAsk => ask !== null);
  }

  private find(runId: string): WorkflowRunDetail | undefined {
    return this.runs.find((run) => run.summary.run_id === runId);
  }

  private changed(hooks: MockHooks, runId: string | null, workflow: string | null): void {
    hooks.transient({
      type: "workflow_changed",
      reason: "run",
      workflow,
      run_id: runId,
      ask: null,
    });
  }

  private setStatus(
    run: WorkflowRunDetail,
    status: WorkflowRunStatus,
    detail: string | null,
  ): void {
    const now = new Date().toISOString();
    run.summary = {
      ...run.summary,
      status,
      detail,
      ask: status === "waiting" ? run.summary.ask : null,
      updated_at: now,
      finished_at:
        status === "succeeded" ||
        status === "stopped" ||
        status === "failed" ||
        status === "cancelled"
          ? now
          : null,
    };
  }

  handle(request: WorkflowRequest, hooks: MockHooks): void {
    const settings = () => ({
      settings: { enabled: this.enabled },
      dir: DIR,
      editable: true,
      can_run: true,
    });
    switch (request.type) {
      case "get_settings":
        hooks.ok({ type: "workflow_settings", settings: settings() });
        return;
      case "set_settings":
        this.enabled = request.settings.enabled;
        hooks.ok({ type: "workflow_settings", settings: settings() });
        hooks.transient({
          type: "workflow_changed",
          reason: "settings",
          workflow: null,
          run_id: null,
          ask: null,
        });
        return;
      case "list":
        hooks.ok({ type: "workflow_definitions", definitions: this.definitions() });
        return;
      case "runs":
        hooks.ok({
          type: "workflow_runs",
          runs: this.runs
            .map((run) => run.summary)
            .filter((run) => !request.workflow || run.workflow === request.workflow)
            .filter((run) => !request.subject || run.subject === request.subject)
            .filter((run) => (request.tags ?? []).every((tag) => run.tags?.includes(tag))),
        });
        return;
      case "run": {
        const run = this.find(request.run_id);
        if (!run) {
          hooks.err(
            "not_found",
            `No workflow run \`${request.run_id}\` exists on this computer.`,
            null,
          );
          return;
        }
        hooks.ok({ type: "workflow_run", run });
        return;
      }
      case "asks":
        hooks.ok({ type: "workflow_asks", asks: this.asks() });
        return;
      case "webhook_url":
      case "rotate_webhook":
        hooks.ok({
          type: "workflow_webhook_url",
          workflow: request.workflow,
          path: "/webhooks/workflows/3f1c9e0b7a5d42e8b6c1f09d2a4e7c3b5d8f1a2c4e6b9d0f3a5c7e9b1d2f4a6c",
        });
        return;
      default:
        break;
    }
    if (!this.enabled) {
      hooks.err(
        "unsupported",
        "Workflows are off on this computer",
        "Turn them on in Settings → Labs → Workflows.",
      );
      return;
    }
    switch (request.type) {
      case "start": {
        const definition = DEFINITIONS.find((entry) => entry.name === request.workflow);
        if (!definition || definition.error) {
          hooks.err("not_found", `No workflow named \`${request.workflow}\` can run.`, null);
          return;
        }
        this.counter += 1;
        const now = new Date().toISOString();
        const runId = `wfr_demo_new_${this.counter}`;
        const run: WorkflowRunDetail = {
          summary: {
            run_id: runId,
            workflow: definition.name,
            title: definition.title,
            version: definition.version,
            trigger: "manual",
            status: "running",
            current_step: definition.steps[0]?.id ?? null,
            detail: null,
            ask: null,
            created_at: now,
            updated_at: now,
            finished_at: null,
          },
          payload: JSON.stringify(request.payload, null, 2),
          steps: definition.steps.map((entry, index) =>
            step(entry.id, entry.kind, entry.summary, index === 0 ? "running" : "pending", {
              started_at: index === 0 ? now : null,
            }),
          ),
        };
        this.runs = [run, ...this.runs];
        hooks.ok({ type: "workflow_runs", runs: [run.summary] });
        this.changed(hooks, runId, definition.name);
        return;
      }
      case "answer": {
        const run = this.find(request.run_id);
        const ask = run?.summary.ask;
        if (!run || !ask || ask.step_id !== request.step_id) {
          hooks.err("conflict", "This question was already answered or its run ended.", null);
          return;
        }
        if (!ask.choices.includes(request.choice)) {
          hooks.err("invalid_request", `Answer with one of: ${ask.choices.join(", ")}.`, null);
          return;
        }
        const now = new Date().toISOString();
        const held = request.choice !== ask.choices[0];
        run.steps = run.steps.map((entry) => {
          if (entry.id === ask.step_id) {
            return { ...entry, status: "succeeded", output: request.choice, finished_at: now };
          }
          if (entry.kind === "stop") {
            return held
              ? {
                  ...entry,
                  status: "succeeded",
                  output: "Held back",
                  started_at: now,
                  finished_at: now,
                }
              : { ...entry, status: "skipped", finished_at: now };
          }
          if (!held && entry.status === "pending") {
            return {
              ...entry,
              status: "succeeded",
              output: "",
              exit_code: 0,
              started_at: now,
              finished_at: now,
            };
          }
          return entry;
        });
        run.summary = { ...run.summary, ask: null, current_step: null };
        this.setStatus(run, held ? "stopped" : "succeeded", held ? "Held back" : null);
        hooks.ok({ type: "workflow_run", run });
        this.changed(hooks, run.summary.run_id, run.summary.workflow);
        return;
      }
      case "signal": {
        const run = this.find(request.run_id);
        const signal = run?.summary.signal;
        if (!run || !signal || signal.name !== request.name) {
          hooks.err("invalid_request", `No run waits for \`${request.name}\`.`, null);
          return;
        }
        const missing = signal.fields.find(
          (field) => field.required && !(field.name in request.payload),
        );
        if (missing) {
          hooks.err("invalid_request", `\`${missing.name}\` is required.`, null);
          return;
        }
        const now = new Date().toISOString();
        const wakeAt = iso(-10 * MINUTE);
        run.steps = run.steps.map((entry) => {
          if (entry.id === signal.step_id) {
            const { wake_at: _, ...rest } = entry;
            return {
              ...rest,
              status: "succeeded",
              output: JSON.stringify(request.payload),
              finished_at: now,
            };
          }
          return entry.id === "settle"
            ? { ...entry, status: "waiting", attempt: 1, started_at: now, wake_at: wakeAt }
            : entry;
        });
        const { signal: _, ...summary } = run.summary;
        run.summary = { ...summary, current_step: "settle", wake_at: wakeAt };
        this.setStatus(run, "running", null);
        hooks.ok({ type: "workflow_run", run });
        this.changed(hooks, run.summary.run_id, run.summary.workflow);
        return;
      }
      case "cancel": {
        const run = this.find(request.run_id);
        if (!run || !["queued", "running", "waiting"].includes(run.summary.status)) {
          hooks.err("conflict", "This run has already ended.", null);
          return;
        }
        run.steps = run.steps.map((entry) =>
          entry.status === "running" || entry.status === "waiting"
            ? { ...entry, status: "cancelled" }
            : entry,
        );
        const { signal: _, wake_at: __, ...summary } = run.summary;
        run.summary = { ...summary, ask: null };
        this.setStatus(run, "cancelled", "Cancelled.");
        hooks.ok({ type: "workflow_run", run });
        this.changed(hooks, run.summary.run_id, run.summary.workflow);
        return;
      }
      case "retry": {
        const run = this.find(request.run_id);
        if (run?.summary.status !== "failed") {
          hooks.err("conflict", "Only a failed run can be retried.", null);
          return;
        }
        const now = new Date().toISOString();
        run.steps = run.steps.map((entry) =>
          entry.status === "failed" || entry.status === "interrupted"
            ? { ...entry, status: "running", error: null, started_at: now, finished_at: null }
            : entry,
        );
        this.setStatus(run, "running", null);
        hooks.ok({ type: "workflow_run", run });
        this.changed(hooks, run.summary.run_id, run.summary.workflow);
        return;
      }
      default:
        hooks.err("invalid_request", "That workflow request is not part of the demo.", null);
    }
  }
}
