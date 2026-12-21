import type {
  Event,
  Memory,
  MemoryChangeReason,
  MemoryFilter,
  MemoryInjection,
  MemoryKind,
  MemoryProject,
  MemoryProjectHint,
  MemoryRequest,
  MemoryRevision,
  MemoryScope,
  MemorySettings,
  MemoryThreadView,
  ProtoError,
  ResponseBody,
} from "@/gen";

type MockHooks = {
  ok: (body: ResponseBody) => void;
  err: (code: ProtoError["code"], message: string, hint: string | null) => void;
  transient: (event: Event) => void;
  threadTitle: (threadId: string) => string | null;
};

const HOUR = 60 * 60_000;
const DAY = 24 * HOUR;

const PROJECTS: MemoryProject[] = [
  {
    key: "git:3f9a1c0e7d2b4a6f8e1c3b5d7f9a1c0e7d2b4a6f",
    display_name: "rein",
    last_path: "/home/you/code/rein",
    excluded: false,
    memory_count: 0,
  },
  {
    key: "git:8b2e4d6f0a1c3e5f7b9d2a4c6e8f0b1d3f5a7c9e",
    display_name: "rein-connect",
    last_path: "/home/you/code/rein-connect",
    excluded: false,
    memory_count: 0,
  },
  {
    key: "git:c1d3e5f7a9b2c4d6e8f0a1b3c5d7e9f1a3b5c7d9",
    display_name: "web",
    last_path: "/home/you/code/web",
    excluded: true,
    memory_count: 0,
  },
];

const REIN = PROJECTS[0] as MemoryProject;
const CONNECT = PROJECTS[1] as MemoryProject;

function project(p: MemoryProject): MemoryScope {
  return { kind: "project", id: p.key, label: p.display_name };
}

function iso(agoMs: number): string {
  return new Date(Date.now() - agoMs).toISOString();
}

/** The seeds keep phase 1's category words; model v2 kinds come from them. */
type Category = "personal" | "project" | "experiential" | "working";

const KIND_OF: Record<Category, MemoryKind | null> = {
  personal: "preference",
  project: "fact",
  experiential: "lesson",
  working: null,
};

/** A demo handle: `m` and six base32 characters from the id. */
function demoHandle(id: string): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let hash = 0;
  for (const char of id) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  let out = "m";
  for (let i = 0; i < 6; i++) {
    out += alphabet[hash % 32];
    hash = Math.floor(hash / 32) + (i + 7) * 2654435761;
    hash >>>= 0;
  }
  return out;
}

/** What Needs review lists: proposed changes and deletes, and open pairs. */
function needsReview(entry: Memory): boolean {
  return (
    (entry.status === "suggested" &&
      (entry.proposal?.kind === "update" || entry.proposal?.kind === "forget")) ||
    (entry.status === "active" && entry.conflicts_with != null)
  );
}

function memory(
  seed: Partial<Memory> & Pick<Memory, "id" | "title" | "scope"> & { category?: Category },
): Memory {
  const { category, ...partial } = seed;
  const origin = partial.origin ?? "agent_proposed";
  const person = origin === "user_authored" || origin === "user_requested";
  const author = person ? "person" : partial.source_harness ? "agent" : "outside";
  const base: Memory = {
    handle: demoHandle(partial.id),
    kind: category ? KIND_OF[category] : "fact",
    author,
    accepted: person || partial.verification === "verified",
    conflicts_with: null,
    valid_to: null,
    last_used_at: null,
    external_ctx: false,
    files_missing_at: null,
    body: "",
    details: null,
    tags: [],
    origin: "agent_proposed",
    status: "active",
    verification: "unverified",
    importance: 3,
    priority: 0,
    pinned: false,
    local_only: false,
    expires_at: null,
    superseded_by: null,
    proposal: null,
    source_harness: null,
    source_thread_id: null,
    source_thread_title: null,
    source_turn_id: null,
    created_at: iso(3 * DAY),
    updated_at: iso(3 * DAY),
    last_accessed_at: null,
    injected_count: 0,
    useful_count: 0,
    not_useful_count: 0,
    revision: 1,
    ...partial,
  };
  return base;
}

function seeds(): Memory[] {
  return [
    memory({
      id: "mem_01",
      title: "Prefers short answers with the command first",
      body: "Lead with the command or the diff, then one or two sentences of why. No recap at the end.",
      category: "personal",
      scope: { kind: "global", id: "global", label: "" },
      origin: "user_authored",
      verification: "user_stated",
      pinned: true,
      injected_count: 41,
      created_at: iso(21 * DAY),
      updated_at: iso(6 * DAY),
    }),
    memory({
      id: "mem_02",
      title: "Run cargo clippy with -D warnings before pushing",
      body: "CI fails on any warning. `cargo clippy --workspace --all-targets -- -D warnings`, one cargo command at a time on the shared box.",
      category: "project",
      scope: project(REIN),
      origin: "user_authored",
      verification: "user_stated",
      injected_count: 18,
      created_at: iso(14 * DAY),
      updated_at: iso(14 * DAY),
    }),
    memory({
      id: "mem_03",
      title: "Auth tests are flaky when the fixture clock is real",
      body: "The login fixture reads the wall clock. Pin it with ManualClock; retrying only hides the race.",
      category: "experiential",
      scope: project(REIN),
      details: { problem: "flaky auth test", outcome: "succeeded", approach: "ManualClock" },
      source_harness: "claude_code",
      source_thread_id: "thr_a",
      source_thread_title: "Fix flaky auth test",
      injected_count: 3,
      useful_count: 2,
      created_at: iso(2 * HOUR),
      updated_at: iso(2 * HOUR),
    }),
    memory({
      id: "mem_04",
      title: "Generated bindings come from the protocol test",
      body: "Never edit apps/ui/src/gen by hand. Run `cargo test -p rein-protocol --test bindings`, then scripts/check-bindings.sh.",
      category: "project",
      scope: project(REIN),
      source_harness: "codex",
      source_thread_id: "thr_d",
      source_thread_title: "Migrate session store to Redis",
      verification: "verified",
      injected_count: 7,
      created_at: iso(5 * DAY),
      updated_at: iso(4 * DAY),
      revision: 2,
    }),
    memory({
      id: "mem_05",
      title: "Relay reconnects use jittered backoff capped at 30 s",
      body: "Start at 500 ms, double, cap 30 s, full jitter. Tests use a fake timer.",
      category: "project",
      scope: project(CONNECT),
      source_harness: "codex",
      source_thread_id: "thr_b",
      source_thread_title: "Ship relay retry with backoff",
      injected_count: 2,
      created_at: iso(18 * HOUR),
      updated_at: iso(18 * HOUR),
    }),
    memory({
      id: "mem_06",
      title: "Docker is not installed on atlas",
      body: "Use podman, or run the container tests on orion.",
      category: "experiential",
      scope: { kind: "machine", id: "atlas", label: "atlas" },
      source_harness: "opencode",
      verification: "disputed",
      not_useful_count: 1,
      created_at: iso(9 * DAY),
      updated_at: iso(1 * DAY),
    }),
    memory({
      id: "mem_07",
      title: "Uses pnpm for every JavaScript project",
      category: "personal",
      scope: { kind: "global", id: "global", label: "" },
      status: "suggested",
      proposal: { kind: "create" },
      source_harness: "claude_code",
      source_thread_id: "thr_a",
      source_thread_title: "Fix flaky auth test",
      created_at: iso(40 * 60_000),
      updated_at: iso(40 * 60_000),
    }),
    memory({
      id: "mem_08",
      title: "Run cargo clippy with -D warnings before pushing",
      body: "CI fails on any warning. Also run `cargo fmt --all --check` first; it is cheaper.",
      category: "project",
      scope: project(REIN),
      status: "suggested",
      proposal: {
        kind: "update",
        target: "mem_02",
        reason: "fmt failed in CI after clippy passed",
        target_revision: 1,
        body: "CI fails on any warning. Also run `cargo fmt --all --check` first; it is cheaper.",
      },
      source_harness: "codex",
      source_thread_id: "thr_d",
      source_thread_title: "Migrate session store to Redis",
      created_at: iso(25 * 60_000),
      updated_at: iso(25 * 60_000),
    }),
    memory({
      id: "mem_09",
      title: "Halfway through splitting the auth fixture",
      body: "Done: clock. Left: the token fixture and the retry helper.",
      category: "working",
      scope: { kind: "thread", id: "thr_a", label: "Fix flaky auth test" },
      source_harness: "claude_code",
      source_thread_id: "thr_a",
      source_thread_title: "Fix flaky auth test",
      created_at: iso(30 * 60_000),
      updated_at: iso(30 * 60_000),
    }),
    memory({
      id: "mem_10",
      title: "Old staging database host",
      body: "Moved to the managed instance in November.",
      category: "project",
      scope: project(REIN),
      status: "archived",
      source_harness: "codex",
      created_at: iso(40 * DAY),
      updated_at: iso(12 * DAY),
    }),
    // Two threads disagreed this week: a conflict pair (ADR-240).
    memory({
      id: "mem_11",
      title: "Release builds use the nightly toolchain",
      body: "rust-toolchain.toml pins nightly for the release job.",
      category: "project",
      scope: project(REIN),
      source_harness: "codex",
      conflicts_with: "mem_12",
      created_at: iso(3 * DAY),
      updated_at: iso(3 * DAY),
    }),
    memory({
      id: "mem_12",
      title: "Release builds use the stable toolchain",
      body: "The release job moved back to stable in December.",
      category: "project",
      scope: project(REIN),
      source_harness: "claude_code",
      conflicts_with: "mem_11",
      created_at: iso(1 * DAY),
      updated_at: iso(1 * DAY),
    }),
  ];
}

/**
 * The mock daemon's memory (ADR-085). Off by default, exactly as a real
 * daemon starts: Settings → Labs → Memory turns it on.
 */
export class MockMemory {
  /**
   * Whether this device holds `admin`: settings, export and delete-all. The
   * real daemon refuses those without it, and so does the mock.
   */
  editable = true;
  /**
   * Whether this device holds `approve`: writing, editing, pinning,
   * archiving, deleting and reviewing memories. A view-only device has
   * neither flag; a normally paired one (view + approve) has only this.
   */
  canWrite = true;
  private settings: MemorySettings = {
    enabled: false,
    automatic_retrieval: true,
    core_budget_tokens: 800,
    relevant_budget_tokens: 1500,
    working_retention_days: 7,
    archive_unused_after_days: null,
    review_agent_project_memories: false,
  };
  private projects = PROJECTS.map((p) => ({ ...p }));
  /** Project identity suggestions (ADR-247); none until a test adds one. */
  hints: MemoryProjectHint[] = [];
  private memories = new Map(seeds().map((m) => [m.id, m]));
  private revisions = new Map<string, MemoryRevision[]>();
  private disabledThreads = new Set<string>();
  /** Threads Start them fresh reached (ADR-243): they hold nothing now. */
  private freshThreads = new Set<string>();
  private nextId = 100;

  constructor() {
    for (const entry of this.memories.values()) {
      this.revisions.set(entry.id, [
        {
          revision: entry.revision,
          snapshot: entry,
          actor: entry.origin === "user_authored" ? "you" : this.agentName(entry),
          actor_thread_id: entry.source_thread_id,
          reason: entry.origin === "user_authored" ? "written in rein" : "remembered by an agent",
          at: entry.updated_at,
        },
      ]);
    }
  }

  private agentName(entry: Memory): string {
    switch (entry.source_harness) {
      case "claude_code":
        return "Claude Code";
      case "codex":
        return "Codex";
      case "opencode":
        return "OpenCode";
      case "antigravity":
        return "Antigravity";
      default:
        return "an agent";
    }
  }

  private counted(): MemoryProject[] {
    return this.projects.map((p) => ({
      ...p,
      memory_count: [...this.memories.values()].filter(
        (m) => m.scope.kind === "project" && m.scope.id === p.key,
      ).length,
    }));
  }

  private settingsView(): ResponseBody {
    return {
      type: "memory_settings",
      settings: {
        settings: { ...this.settings },
        projects: this.counted(),
        hints: [...this.hints],
        editable: this.editable,
        can_write: this.canWrite,
      },
    };
  }

  private changed(ids: string[], reason: MemoryChangeReason, threadId: string | null = null): void {
    this.hooks?.transient({ type: "memory_changed", ids, reason, thread_id: threadId });
  }

  private hooks: MockHooks | null = null;

  private matches(entry: Memory, filter: MemoryFilter | undefined): boolean {
    const f = filter ?? {};
    if (f.needs_review) {
      return needsReview(entry);
    }
    const statuses = f.statuses?.length ? f.statuses : ["active"];
    if (!statuses.includes(entry.status)) return false;
    if (f.scopes?.length && !f.scopes.includes(entry.scope.kind)) return false;
    if (f.project_key && !(entry.scope.kind === "project" && entry.scope.id === f.project_key)) {
      return false;
    }
    if (f.kinds?.length && !(entry.kind && f.kinds.includes(entry.kind))) return false;
    if (f.authors?.length && !f.authors.includes(entry.author)) return false;
    if (f.out_of_date && !entry.files_missing_at) return false;
    if (f.source_thread_id && entry.source_thread_id !== f.source_thread_id) return false;
    return true;
  }

  private sorted(list: Memory[]): Memory[] {
    return [...list].sort(
      (a, b) =>
        Number(b.pinned) - Number(a.pinned) || Date.parse(b.updated_at) - Date.parse(a.updated_at),
    );
  }

  private page(memories: Memory[]): ResponseBody {
    const all = [...this.memories.values()];
    return {
      type: "memory_page",
      page: {
        memories,
        next_cursor: null,
        suggested_count: all.filter((m) => m.status === "suggested").length,
        needs_review_count: all.filter(
          (m) => m.status === "active" && m.verification === "disputed",
        ).length,
      },
    };
  }

  private bump(entry: Memory, patch: Partial<Memory>, reason: string): Memory {
    const next: Memory = {
      ...entry,
      ...patch,
      revision: entry.revision + 1,
      updated_at: new Date().toISOString(),
    };
    this.memories.set(next.id, next);
    const history = this.revisions.get(next.id) ?? [];
    this.revisions.set(next.id, [
      {
        revision: next.revision,
        snapshot: next,
        actor: "you",
        actor_thread_id: null,
        reason,
        at: next.updated_at,
      },
      ...history,
    ]);
    return next;
  }

  private threadView(threadId: string): MemoryThreadView {
    const at = iso(5 * 60_000);
    const sent = (id: string, tier: "core" | "relevant", reasons: string[], tokens: number) => {
      const entry = this.memories.get(id);
      const injection: MemoryInjection = {
        memory_id: id,
        handle: `m${id.slice(-2).padStart(6, "q")}`,
        title: entry?.title ?? null,
        revision: entry?.revision ?? 1,
        tier,
        delivery: "prompt",
        tokens,
        reasons,
        turn_id: null,
        at,
      };
      return injection;
    };
    const injections =
      threadId === "thr_a"
        ? [
            sent("mem_01", "core", ["pinned", "written by you", "scope: personal"], 38),
            sent("mem_02", "core", ["written by you", "scope: project"], 41),
            sent("mem_03", "relevant", ["keyword: auth, flaky, fixture", "scope: project"], 36),
          ]
        : threadId === "thr_b"
          ? [sent("mem_05", "relevant", ["keyword: relay, backoff", "scope: project"], 27)]
          : [];
    const all = [...this.memories.values()];
    return {
      thread_id: threadId,
      disabled: this.disabledThreads.has(threadId),
      project: threadId === "thr_b" ? (this.counted()[1] ?? null) : (this.counted()[0] ?? null),
      injections,
      earlier_injections: threadId === "thr_a" ? 4 : 0,
      created: all.filter((m) => m.source_thread_id === threadId),
      updated: [],
    };
  }

  /** Handles one memory request. Returns false when the body is not memory. */
  handle(request: MemoryRequest, hooks: MockHooks): void {
    this.hooks = hooks;
    const allowedOff = [
      "get_settings",
      "set_settings",
      "set_project_excluded",
      "stats",
      "export",
      "delete_all",
      "deliveries",
      "start_fresh",
    ];
    if (!this.settings.enabled && !allowedOff.includes(request.type)) {
      hooks.err(
        "unsupported",
        "Memory is off on this machine",
        "Turn it on in Settings → Labs → Memory.",
      );
      return;
    }
    const admin = ["set_settings", "set_project_excluded", "export", "delete_all"];
    const approve = [
      "create",
      "update",
      "set_pinned",
      "archive",
      "restore",
      "delete",
      "review",
      "set_thread_disabled",
      "start_fresh",
      "not_relevant",
    ];
    if (
      (admin.includes(request.type) && !this.editable) ||
      (approve.includes(request.type) && !this.canWrite)
    ) {
      hooks.err("forbidden", "this device's pairing does not allow that", null);
      return;
    }
    switch (request.type) {
      case "get_settings":
        hooks.ok(this.settingsView());
        return;
      case "set_settings": {
        const u = request.update;
        this.settings = {
          ...this.settings,
          ...(u.enabled != null ? { enabled: u.enabled } : {}),
          ...(u.automatic_retrieval != null ? { automatic_retrieval: u.automatic_retrieval } : {}),
          ...(u.core_budget_tokens != null ? { core_budget_tokens: u.core_budget_tokens } : {}),
          ...(u.relevant_budget_tokens != null
            ? { relevant_budget_tokens: u.relevant_budget_tokens }
            : {}),
          ...(u.working_retention_days != null
            ? { working_retention_days: u.working_retention_days }
            : {}),
          ...(u.archive_unused_after_days !== undefined
            ? { archive_unused_after_days: u.archive_unused_after_days }
            : {}),
          ...(u.review_agent_project_memories != null
            ? { review_agent_project_memories: u.review_agent_project_memories }
            : {}),
        };
        hooks.ok(this.settingsView());
        this.changed([], "settings");
        return;
      }
      case "set_project_excluded": {
        const entry = this.projects.find((p) => p.key === request.key);
        if (!entry) {
          hooks.err("not_found", "memory has not seen that project", null);
          return;
        }
        entry.excluded = request.excluded;
        hooks.ok(this.settingsView());
        this.changed([], "settings");
        return;
      }
      case "stats": {
        const all = [...this.memories.values()];
        hooks.ok({
          type: "memory_stats",
          stats: {
            active: all.filter((m) => m.status === "active").length,
            suggested: all.filter((m) => m.status === "suggested").length,
            archived: all.filter((m) => m.status === "archived").length,
            superseded: all.filter((m) => m.status === "superseded").length,
            needs_review: all.filter(needsReview).length,
            storage_bytes: 98_304 + all.length * 2_048,
            injected_since_start: 71,
            injection_timeouts: 0,
            check_timeouts: 0,
            injection_failures: 0,
            last_error: null,
            last_error_at: null,
          },
        });
        return;
      }
      case "export":
        hooks.ok({
          type: "memory_export",
          export: {
            version: 1,
            exported_at: new Date().toISOString(),
            memories: [...this.memories.values()],
            revisions: [...this.revisions.entries()].flatMap(([memory_id, list]) =>
              list.map((revision) => ({ memory_id, revision })),
            ),
          },
        });
        return;
      case "delete_all": {
        const scope = request.scope;
        const removed = [...this.memories.values()].filter((m) =>
          scope.kind === "all"
            ? true
            : scope.kind === "global"
              ? m.scope.kind === "global"
              : scope.kind === "project"
                ? m.scope.kind === "project" && m.scope.id === scope.key
                : m.scope.kind === "thread" && m.scope.id === scope.thread_id,
        );
        for (const m of removed) {
          this.memories.delete(m.id);
          this.revisions.delete(m.id);
        }
        hooks.ok({ type: "memory_deleted", count: removed.length });
        this.changed(
          removed.map((m) => m.id),
          "deleted",
        );
        return;
      }
      case "list":
        hooks.ok(
          this.page(
            this.sorted([...this.memories.values()].filter((m) => this.matches(m, request.filter))),
          ),
        );
        return;
      case "search": {
        const words = request.query
          .toLowerCase()
          .split(/[^\p{L}\p{N}_]+/u)
          .filter((w) => w.length > 1);
        const hits = [...this.memories.values()].filter(
          (m) =>
            this.matches(m, request.filter) &&
            words.some((w) => `${m.title} ${m.body} ${m.tags.join(" ")}`.toLowerCase().includes(w)),
        );
        hooks.ok(this.page(this.sorted(hits)));
        return;
      }
      case "get": {
        const entry = this.memories.get(request.id);
        if (!entry) hooks.err("not_found", `no memory ${request.id} here`, null);
        else hooks.ok({ type: "memory_item", memory: entry });
        return;
      }
      case "revisions": {
        if (!this.memories.has(request.id)) {
          hooks.err("not_found", `no memory ${request.id} here`, null);
          return;
        }
        hooks.ok({
          type: "memory_revisions",
          id: request.id,
          revisions: this.revisions.get(request.id) ?? [],
        });
        return;
      }
      case "create": {
        const draft = request.draft;
        const title = draft.title.trim().replace(/\s+/g, " ");
        if (!title) {
          hooks.err("invalid_request", "a memory needs a title", null);
          return;
        }
        if (/(ghp_|sk-|github_pat_)[A-Za-z0-9_-]{12,}/.test(`${title} ${draft.body}`)) {
          hooks.err(
            "invalid_request",
            "this looks like it contains an API key or access token; rein does not keep credentials in memory, so remove it and save again",
            null,
          );
          return;
        }
        const scope: MemoryScope =
          draft.scope.kind === "project"
            ? (() => {
                const key = draft.scope.key;
                const found = this.projects.find((p) => p.key === key);
                return { kind: "project" as const, id: key, label: found?.display_name ?? "" };
              })()
            : { kind: "global", id: "global", label: "" };
        const id = `mem_${this.nextId++}`;
        const now = new Date().toISOString();
        const entry = memory({
          id,
          title,
          body: draft.body.trim(),
          kind: draft.kind,
          local_only: draft.local_only ?? false,
          scope,
          origin: "user_authored",
          verification: "user_stated",
          pinned: draft.pinned ?? false,
          created_at: now,
          updated_at: now,
        });
        this.memories.set(id, entry);
        this.revisions.set(id, [
          {
            revision: 1,
            snapshot: entry,
            actor: "you",
            actor_thread_id: null,
            reason: "written in rein",
            at: now,
          },
        ]);
        hooks.ok({ type: "memory_item", memory: entry });
        this.changed([id], "created");
        return;
      }
      case "update": {
        const entry = this.memories.get(request.id);
        if (!entry) {
          hooks.err("not_found", `no memory ${request.id} here`, null);
          return;
        }
        if (request.expected_revision != null && request.expected_revision !== entry.revision) {
          hooks.err(
            "conflict",
            "this memory changed since you opened it; reload it and edit again",
            null,
          );
          return;
        }
        const p = request.patch;
        const next = this.bump(
          entry,
          {
            ...(p.title != null ? { title: p.title } : {}),
            ...(p.body != null ? { body: p.body } : {}),
            ...(p.kind != null ? { kind: p.kind } : {}),
            ...(p.local_only != null ? { local_only: p.local_only } : {}),
            ...(entry.status === "active" ? { accepted: true } : {}),
          },
          "edited in rein",
        );
        hooks.ok({ type: "memory_item", memory: next });
        this.changed([next.id], "updated");
        return;
      }
      case "set_pinned":
      case "archive":
      case "restore": {
        const entry = this.memories.get(request.id);
        if (!entry) {
          hooks.err("not_found", `no memory ${request.id} here`, null);
          return;
        }
        const next =
          request.type === "set_pinned"
            ? this.bump(entry, { pinned: request.pinned }, request.pinned ? "pinned" : "unpinned")
            : this.bump(
                entry,
                { status: request.type === "archive" ? "archived" : "active" },
                request.type === "archive" ? "archived" : "restored",
              );
        hooks.ok({ type: "memory_item", memory: next });
        this.changed(
          [next.id],
          request.type === "archive"
            ? "archived"
            : request.type === "restore"
              ? "restored"
              : "updated",
        );
        return;
      }
      case "delete": {
        if (!this.memories.delete(request.id)) {
          hooks.err("not_found", `no memory ${request.id} here`, null);
          return;
        }
        this.revisions.delete(request.id);
        hooks.ok({ type: "memory_deleted", count: 1 });
        this.changed([request.id], "deleted");
        return;
      }
      case "review": {
        const entry = this.memories.get(request.id);
        if (entry?.status !== "suggested") {
          hooks.err("conflict", "that memory is not waiting for review", null);
          return;
        }
        const decision = request.decision;
        if (decision.decision === "reject") {
          this.memories.delete(entry.id);
          hooks.ok({ type: "memory_deleted", count: 1 });
          this.changed([entry.id], "reviewed");
          return;
        }
        let suggestion = entry;
        if (decision.decision === "edit") {
          suggestion = {
            ...entry,
            ...(decision.patch.title != null ? { title: decision.patch.title } : {}),
            ...(decision.patch.body != null ? { body: decision.patch.body } : {}),
          };
        }
        const proposal = suggestion.proposal;
        // The daemon's rule (`Change::only_proposal_fields`): an accepted
        // change to another memory carries a title, body, kind and tags.
        if (
          proposal?.kind === "update" &&
          decision.decision === "edit" &&
          decision.patch.local_only != null
        ) {
          hooks.err(
            "invalid_request",
            "a proposed change carries only a title, a body, a kind and tags; change the memory's other fields on the memory itself",
            null,
          );
          return;
        }
        if (proposal?.kind === "forget") {
          const target = this.memories.get(proposal.target);
          if (!target || target.revision !== proposal.target_revision) {
            hooks.err(
              "conflict",
              target
                ? `“${target.title}” changed after ${this.agentName(entry)} proposed this.`
                : "the memory this suggestion was about no longer exists; reject the suggestion",
              null,
            );
            return;
          }
        }
        if (proposal?.kind === "update") {
          const target = this.memories.get(proposal.target);
          if (target && target.revision !== proposal.target_revision) {
            hooks.err(
              "conflict",
              `“${target.title}” changed after ${this.agentName(entry)} proposed this.`,
              null,
            );
            return;
          }
          this.memories.delete(entry.id);
          if (!target) {
            hooks.ok({ type: "memory_deleted", count: 1 });
          } else {
            const edited = decision.decision === "edit" ? decision.patch : null;
            const title = edited?.title ?? proposal.title;
            const body = edited?.body ?? proposal.body;
            const kind = edited?.kind ?? proposal.new_kind;
            const tags = edited?.tags ?? proposal.tags;
            const next = this.bump(
              target,
              {
                ...(title != null ? { title } : {}),
                ...(body != null ? { body } : {}),
                ...(kind != null ? { kind } : {}),
                ...(tags != null ? { tags } : {}),
                accepted: true,
              },
              `accepted a change ${this.agentName(entry)} proposed`,
            );
            hooks.ok({ type: "memory_item", memory: next });
          }
        } else if (proposal?.kind === "forget") {
          this.memories.delete(proposal.target);
          this.memories.delete(entry.id);
          hooks.ok({ type: "memory_deleted", count: 1 });
        } else {
          const next = this.bump(
            suggestion,
            { status: "active", verification: "verified", proposal: null },
            "accepted",
          );
          hooks.ok({ type: "memory_item", memory: next });
        }
        this.changed([entry.id], "reviewed");
        return;
      }
      case "accept": {
        const entry = this.memories.get(request.id);
        if (!entry) {
          hooks.err("not_found", `no memory ${request.id} here`, null);
          return;
        }
        const next = entry.accepted ? entry : this.bump(entry, { accepted: true }, "accepted");
        hooks.ok({ type: "memory_item", memory: next });
        this.changed([next.id], "updated");
        return;
      }
      case "resolve_conflict": {
        const kept = this.memories.get(request.keep);
        const otherId = kept?.conflicts_with;
        if (!kept || !otherId) {
          hooks.err("conflict", "that memory is not in a conflict pair any more", null);
          return;
        }
        const next = this.bump(
          kept,
          { accepted: true, conflicts_with: null },
          "kept in a conflict",
        );
        const other = this.memories.get(otherId);
        if (other) {
          this.bump(
            other,
            {
              status: "superseded",
              superseded_by: kept.id,
              conflicts_with: null,
              valid_to: new Date().toISOString(),
            },
            "the other side of a conflict was kept",
          );
        }
        hooks.ok({ type: "memory_item", memory: next });
        this.changed([next.id, otherId], "reviewed");
        return;
      }
      case "thread": {
        if (!hooks.threadTitle(request.thread_id)) {
          hooks.err("not_found", `no thread ${request.thread_id}`, null);
          return;
        }
        hooks.ok({ type: "memory_thread", thread: this.threadView(request.thread_id) });
        return;
      }
      case "set_thread_disabled": {
        if (request.disabled) this.disabledThreads.add(request.thread_id);
        else this.disabledThreads.delete(request.thread_id);
        hooks.ok({ type: "memory_thread", thread: this.threadView(request.thread_id) });
        this.changed([], "settings", request.thread_id);
        return;
      }
      case "deliveries": {
        // The demo thread was shown the notes it lists as sent (ADR-243),
        // until it starts fresh.
        const held =
          !this.freshThreads.has("thr_a") &&
          this.threadView("thr_a").injections.some((entry) => entry.memory_id === request.id);
        hooks.ok({
          type: "memory_deliveries",
          deliveries: {
            id: request.id,
            threads: held
              ? [
                  {
                    thread_id: "thr_a",
                    title: hooks.threadTitle("thr_a") ?? "thr_a",
                    at: iso(5 * 60_000),
                    working: false,
                  },
                ]
              : [],
          },
        });
        return;
      }
      case "start_fresh": {
        const started = request.thread_ids.filter((id) => hooks.threadTitle(id) !== null);
        for (const id of started) this.freshThreads.add(id);
        hooks.ok({
          type: "memory_started_fresh",
          result: {
            started,
            skipped: request.thread_ids.filter((id) => !started.includes(id)),
          },
        });
        return;
      }
      case "not_relevant": {
        const entry = this.memories.get(request.id);
        if (entry)
          this.memories.set(request.id, { ...entry, not_useful_count: entry.not_useful_count + 1 });
        hooks.ok({ type: "memory_feedback", id: request.id });
        return;
      }
      case "text":
        // Memory as text runs the daemon's own Markdown codec, retrieval and
        // importers; the demo has none of them.
        hooks.err("unsupported", "Not available in the demo", null);
        return;
      case "project": {
        this.projectAction(request.action, hooks);
        return;
      }
    }
  }

  /** A project identity action (ADR-247), as the daemon applies it. */
  private projectAction(
    action: Extract<MemoryRequest, { type: "project" }>["action"],
    hooks: MockHooks,
  ): void {
    const admin = action.action !== "move_notes" && action.action !== "dismiss_hint";
    if (admin ? !this.editable : !this.canWrite) {
      hooks.err("forbidden", "this device's pairing does not allow that", null);
      return;
    }
    const settle = (matches: (hint: MemoryProjectHint) => boolean) => {
      this.hints = this.hints.filter((hint) => !matches(hint));
    };
    let moved = 0;
    let merged = 0;
    switch (action.action) {
      case "merge": {
        const from = this.projects.find((p) => p.key === action.from);
        if (!from || action.from === action.into) {
          hooks.err("invalid_request", "those are one project already", null);
          return;
        }
        from.identity = {
          remotes: [],
          aliases: [],
          split_by_remote: false,
          linked_to: null,
          ...from.identity,
          merged_into: action.into,
        };
        settle((hint) => hint.subject === action.from && hint.target === action.into);
        break;
      }
      case "link": {
        const local = this.projects.find((p) => p.key === action.anchor);
        if (local) {
          local.identity = {
            remotes: [],
            aliases: [],
            split_by_remote: false,
            merged_into: null,
            linked_to: action.project_id,
          };
        }
        settle((hint) => hint.subject === action.anchor);
        break;
      }
      case "split_fork":
        settle((hint) => hint.kind === "split" && hint.subject === action.project_id);
        break;
      case "move_notes": {
        for (const entry of [...this.memories.values()]) {
          if (entry.scope.kind !== "project" || entry.scope.id !== action.from) continue;
          if (action.ids && !action.ids.includes(entry.id)) continue;
          const twin = [...this.memories.values()].find(
            (other) =>
              other.scope.kind === "project" &&
              other.scope.id === action.to &&
              other.title === entry.title &&
              other.body === entry.body,
          );
          if (twin) {
            this.bump(entry, { status: "superseded", superseded_by: twin.id }, "moved");
            merged += 1;
          } else {
            const target = this.projects.find((p) => p.key === action.to);
            this.bump(
              entry,
              { scope: { kind: "project", id: action.to, label: target?.display_name ?? "" } },
              "moved",
            );
            moved += 1;
          }
        }
        break;
      }
      case "dismiss_hint":
        settle(
          (hint) =>
            hint.kind === action.hint.kind &&
            hint.subject === action.hint.subject &&
            hint.target === action.hint.target,
        );
        break;
    }
    const view = this.settingsView();
    if (view.type !== "memory_settings") return;
    hooks.ok({
      type: "memory_project",
      outcome: { moved, merged, skipped: 0, settings: view.settings },
    });
    this.changed([], "settings");
  }
}
