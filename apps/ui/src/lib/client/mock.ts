import {
  DEMO_IMAGE_BYTES,
  DEMO_IMAGE_ID,
  DEMO_IMAGE_MIME,
  DEMO_IMAGE_NAME,
  DEMO_LOG_BYTES,
  DEMO_LOG_ID,
  DEMO_LOG_NAME,
} from "@/features/attachments/demo";
import { BinaryKind, decodeFrame, encodeFrame } from "@/features/attachments/frames";
import { DEMO_SCENARIO } from "@/features/demo/demoMode";
import { createMockFs } from "@/features/ide/mockFs";
import type {
  AccountLimit,
  AccountLimitsInterval,
  AccountLimitsReport,
  AcpAgent,
  AcpAgentSpec,
  AgentState,
  AgentToolSettings,
  Attachment,
  AutoResumePolicy,
  BlobInfo,
  ClientFrame,
  ClientRequest,
  DictationSettings,
  DirectDevice,
  DirectoryListing,
  Event,
  FsTurnChanges,
  GoalSupport,
  HarnessKind,
  HarnessModel,
  HarnessModelCatalog,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  HostLoad,
  HostSummary,
  Item,
  LimitStatus,
  LimitsReport,
  LimitWindow,
  LocalServer,
  LocalServersRequest,
  LocalServersView,
  MachineAppearance,
  MachineColor,
  McpImportPreview,
  McpRequest,
  McpServerInput,
  McpServerView,
  McpSyncConflict,
  McpSyncMachine,
  McpSyncStatus,
  McpTestCallResult,
  McpToolInfo,
  McpTransportView,
  ModelPriceOverride,
  NativeSubagent,
  NativeSubagentTranscript,
  NativeTranscriptEntry,
  PairScope,
  Project,
  ProjectClone,
  ProjectSource,
  ProtoError,
  ProxyEnvLine,
  ProxyHarnessOverride,
  ProxyModel,
  ProxyModelCatalog,
  ProxyProfile,
  ProxyProfilePatch,
  ProxyTestReport,
  QueuedMessage,
  Resets,
  ResponseBody,
  ResumeSchedule,
  SeqEvent,
  ServerFrame,
  SkillConflict,
  SkillDiff,
  SkillForeignEntry,
  SkillImportPreview,
  SkillInstallState,
  SkillInventory,
  SkillSource,
  SkillSummary,
  SkillSyncStatus,
  SkippedWorktree,
  SubagentView,
  TerminalExit,
  TerminalInfo,
  TerminalShell,
  TextGenerationSettings,
  ThreadGoal,
  ThreadId,
  ThreadLifecycleSettings,
  ThreadOrderKey,
  ThreadSection,
  ThreadSummary,
  ToolCall,
  TrackedWorktree,
  TransportStatus,
  TurnStatus,
  Usage,
  UsageGroup,
  UsageGroupBy,
  UsagePrices,
  UsageReport,
  UsageSeries,
  UsageTotals,
  WorktreeCleanupReport,
  WorktreeSettings,
} from "@/gen";
import { sameIds, trimModelId } from "@/lib/model-id";
import { decodeBinaryFrame, encodeBinaryFrame, BinaryKind as TerminalBinaryKind } from "./binary";
import { mockProviderCatalog, mockRegistryAgents, mockRegistryPlan } from "./mockAcpRegistry";
import type { MockComputer } from "./mockComputer";
import { MockDevices } from "./mockDevices";
import { demoGuide, MockForge } from "./mockForge";
import { MockHomeWidgets } from "./mockHomeWidgets";
import {
  DEMO_APP,
  DEMO_APP_SERVER,
  DEMO_APP_TOOL_CALL_ID,
  DEMO_MATH_REPLY,
  demoAppResponse,
  demoAppToolCall,
} from "./mockMcpApps";
import { MockMemory } from "./mockMemory";
import { MockProjectConfig } from "./mockProjectConfig";
import { MockProjectFolders } from "./mockProjectFolders";
import { MockVoiceWords } from "./mockVoiceWords";
import type { MockWorkflows } from "./mockWorkflows";
import type { Transport, TransportHandlers } from "./types";

type MockThread = {
  summary: ThreadSummary;
  events: Event[];
  wire: SeqEvent[];
  /** Messages waiting for the mock turn to finish. */
  queued?: QueuedMessage[];
  /** The queue revision the mock last published. */
  queueRevision?: number;
  /** Whether the thread was settled when it was archived, so Restore puts it back there. */
  archivedFromSettled?: boolean;
};

type MockApproval = {
  threadId: string;
  approvalId: string;
  turnId: string;
};

type MockTerminal = {
  info: TerminalInfo;
  seq: number;
  scrollback: string;
  line: string;
};

type MockBlob = {
  bytes: Uint8Array;
  name: string;
  mime: string;
  size: number;
  created_at: string;
};

type MockUpload = {
  uploadId: string;
  streamId: number;
  name: string;
  size: number;
  mimeHint: string | null;
  chunks: Uint8Array[];
  received: number;
  nextSeq: number;
  committed: string | null;
};

type SkillsBody = Extract<ClientRequest, { type: `skills_${string}` }>;

const HOUR = 3_600_000;
const DAY = 24 * HOUR;

/** Every scope, in order: what a direct pairing grants unless some are named. */
const PAIR_SCOPE_ORDER: readonly PairScope[] = ["view", "approve", "terminal", "files", "admin"];
const NETWORK_PORT = 47810;

const iso = (offsetMs = 0) => new Date(Date.now() + offsetMs).toISOString();
/** The colour each mock computer wears in the demo (ADR-150). */
const MOCK_COMPUTER_COLORS: Record<string, MachineColor> = { atlas: "teal", orion: "violet" };

/** The mock account's atlas (`remoteStore`), which the plain mock daemon is. */
const MOCK_ATLAS_MACHINE_ID = "mock-machine-atlas";

/**
 * Where the demo daemon's tail-first read starts (ADR-229): just after the
 * completion before the newest `turns` turns' first rows, or `undefined`
 * when the range holds no more turns than that.
 */
function mockTailCut(records: SeqEvent[], turns: number): number | undefined {
  const firstRow = new Map<string, number>();
  for (const record of records) {
    const turn = "turn_id" in record.event ? record.event.turn_id : undefined;
    if (turn && !firstRow.has(turn)) firstRow.set(turn, record.seq);
  }
  const starts = records.filter((record) => record.event.type === "turn_started");
  const oldest = starts.at(-turns);
  if (starts.length <= turns || !oldest || !("turn_id" in oldest.event)) return undefined;
  const from = firstRow.get(oldest.event.turn_id ?? "") ?? oldest.seq;
  const completed = records.filter(
    (record) => record.event.type === "turn_completed" && record.seq < from,
  );
  return completed.at(-1)?.seq;
}

/**
 * Encodes a mock frame the way the daemon does: `u64` fields arrive as JSON
 * numbers, never as `bigint`, so the browser decodes them with `JSON.parse`.
 */
function wire(frame: unknown): string {
  return JSON.stringify(frame, (_key, value) =>
    typeof value === "bigint" ? Number(value) : value,
  );
}

function uid(prefix: string): string {
  return `${prefix}_${Math.random().toString(36).slice(2, 10)}`;
}

function messageItem(
  itemId: string,
  role: "user" | "assistant" | "system",
  text: string,
  attachments: Attachment[] = [],
): Item {
  return { kind: "message", item_id: itemId, role, text, attachments };
}

function userMessage(
  threadId: string,
  turnId: string,
  itemId: string,
  text: string,
  attachments: Attachment[] = [],
): Event {
  return {
    type: "item_completed",
    thread_id: threadId,
    turn_id: turnId,
    item: messageItem(itemId, "user", text, attachments),
  };
}

function assistantMessage(threadId: string, turnId: string, itemId: string, text: string): Event {
  return {
    type: "item_completed",
    thread_id: threadId,
    turn_id: turnId,
    item: messageItem(itemId, "assistant", text),
  };
}

/** One of Claude's own subagents as the daemon journals it (ADR-155). */
function nativeSubagent(
  overrides: Partial<NativeSubagent> & Pick<NativeSubagent, "task_id" | "title" | "started_at">,
): NativeSubagent {
  return {
    tool_call_id: null,
    prompt: `${overrides.title}. Report what you find in a few lines.`,
    agent_type: "general-purpose",
    model: "mock-claude-a",
    status: "running",
    background: false,
    depth: 1,
    parent_task_id: null,
    finished_at: null,
    activity: null,
    tool_uses: 0,
    tokens: 0,
    summary: null,
    ...overrides,
  };
}

/**
 * What a mock harness subagent did, the shape the daemon reads from the
 * harness's own record (ADR-156). Dev and tests only.
 */
function mockNativeTranscript(subagent: NativeSubagent): NativeSubagentTranscript {
  const entries: NativeTranscriptEntry[] = [
    {
      item: {
        kind: "message",
        item_id: `${subagent.task_id}-ask`,
        role: "user",
        text: subagent.prompt ?? subagent.title,
        attachments: [],
      },
      at: subagent.started_at,
    },
    {
      item: {
        kind: "tool_call",
        item_id: `${subagent.task_id}-read`,
        tool_call: toolCall({
          tool_call_id: `${subagent.task_id}-read`,
          name: "Read",
          summary: "apps/ui/src/features/subagents/SubagentsPanel.tsx",
        }),
      },
      at: subagent.started_at,
    },
  ];
  if (subagent.summary) {
    entries.push({
      item: {
        kind: "message",
        item_id: `${subagent.task_id}-reply`,
        role: "assistant",
        text: subagent.summary,
        attachments: [],
      },
      at: subagent.finished_at,
    });
  }
  return {
    task_id: subagent.task_id,
    entries,
    found: true,
    truncated: false,
    cursor: entries.length,
    partial: false,
  };
}

function toolCall(
  overrides: Partial<ToolCall> & Pick<ToolCall, "tool_call_id" | "name" | "summary">,
): ToolCall {
  return {
    status: "completed",
    input: null,
    output: null,
    started_at: iso(-8_000),
    completed_at: iso(-7_400),
    ...overrides,
  };
}

function usage(input: number, output: number, durationMs: number, costMicros: number): Usage {
  return {
    input_tokens: input,
    output_tokens: output,
    cached_input_tokens: Math.round(input * 0.42),
    cost_micros: costMicros,
    duration_ms: durationMs,
    // The daemon derives these; the mock fixes a plausible tool-free share.
    generation_ms: Math.round(durationMs * 0.8),
    tps: Math.round(output / (durationMs * 0.0008)),
  };
}

const TOTAL_USAGE: Usage = usage(3_000, 15_400, 252_000, 420_000);

/** What a mock thread billed when its entry names nothing else. */
const DEFAULT_THREAD_USAGE: Usage = usage(12_000, 3_400, 42_000, 31_000);

/** Settled at `at`, which clears the pin, the order keys and the snooze, as the daemon does. */
function mockSettled(summary: ThreadSummary, at: string): ThreadSummary {
  const {
    pinned_at: _pinnedAt,
    pin_order_key: _pinKey,
    active_order_key: _activeKey,
    snooze_until: _snoozeUntil,
    ...rest
  } = summary;
  return {
    ...rest,
    tab: "settled",
    pinned: false,
    snoozed_until: null,
    settled_override: "settled",
    settled_at: at,
    section: "settled",
  };
}

/**
 * Un-settled at `at`. This ends the archive too: an archived thread is always
 * settled (ADR-274).
 */
function mockUnsettled(summary: ThreadSummary, at: string): ThreadSummary {
  const { settled_at: _settledAt, archived_at: _archivedAt, ...rest } = summary;
  return {
    ...rest,
    tab: summary.tab === "settled" ? "done" : summary.tab,
    settled_override: "active",
    unsettled_at: at,
    section: summary.pinned ? "pinned" : "active",
  };
}

/** A drag into Active: unpinned, un-settled and awake, at its key (`thread_lifecycle` 3). */
function intoActive(summary: ThreadSummary, orderKey: string | undefined): ThreadSummary {
  const {
    pinned_at: _pinnedAt,
    pin_order_key: _pinKey,
    settled_at: _settledAt,
    archived_at: _archivedAt,
    snooze_until: _snoozeUntil,
    snoozed_at: _snoozedAt,
    ...rest
  } = summary;
  const next: ThreadSummary = {
    ...rest,
    tab: summary.tab === "settled" ? "done" : summary.tab,
    pinned: false,
    snoozed_until: null,
    ...(summary.settled_override === "settled" ? { settled_override: "active" as const } : {}),
    ...(orderKey ? { active_order_key: orderKey } : {}),
  };
  return { ...next, section: mockSection(next) };
}

/**
 * The ADR-056 section a mock summary sits in, worked out from its stored
 * fields the way the daemon's `section` does (Snoozed, Settled, Pinned,
 * Working, Active).
 */
function mockSection(summary: ThreadSummary): ThreadSection {
  const until = summary.snoozed_until ? Date.parse(summary.snoozed_until) : 0;
  if (until > Date.now()) return "snoozed";
  if (summary.settled_override === "settled") return "settled";
  if (summary.pinned) return "pinned";
  return summary.working ? "working" : "active";
}

/** Whether an agent state means a turn is in flight. */
function workingAgentState(state: ThreadSummary["agent_state"]): boolean {
  return (
    state === "thinking" ||
    state === "searching" ||
    state === "reading" ||
    state === "editing" ||
    state === "running_tool" ||
    state === "awaiting_approval"
  );
}

/** The files the mock turn touched, matching the mock workspace snapshots. */
function turnChanges(threadId: string, turnId: string): FsTurnChanges {
  return {
    thread_id: threadId,
    turn_id: turnId,
    complete: false,
    note: null,
    files: [
      {
        path: "tests/setup.ts",
        added: 4,
        removed: 1,
        before_etag: "mock-before-setup",
        after_etag: "mock-after-setup",
        baseline: "present",
      },
      {
        path: "src/auth/session.test.ts",
        added: 12,
        removed: 2,
        before_etag: "mock-before-test",
        after_etag: "mock-after-test",
        baseline: "present",
      },
    ],
  };
}

const continuedText = [
  "The failure only reproduces under the CI runner because the fake clock is installed after the database pool opens, so the first `find` races the timer advance.",
  "\n\nI traced it to `tests/setup.ts`: `vi.useFakeTimers()` runs in `beforeEach`, but `db.connect()` is module-scoped and settles on a real timer from the previous test file.",
  "\n\nI can pin the clock in the setup hook and make the pool lazy, then run the suite three times with `CI=1` to confirm the race is gone.",
  "\n\nOne more check: `session.test.ts` asserts the expiry boundary with `Date.now()` directly. I'd switch that to the injected clock so the test cannot drift when the suite runs near midnight.",
].join("");

/**
 * A thread's history, stamped around the thread's own last activity so a
 * three-hour-old turn never claims to have started a moment ago.
 */
function historyFor(thread: ThreadSummary): Event[] {
  const shift = Date.parse(thread.last_activity) + 5_000 - Date.now();
  const move = (value: string | null | undefined) =>
    value ? new Date(Date.parse(value) + shift).toISOString() : (value ?? null);
  return buildHistory(thread).map((event) => {
    if (event.type === "turn_started")
      return { ...event, started_at: move(event.started_at) ?? "" };
    if (event.type === "tool_call") {
      return {
        ...event,
        tool_call: {
          ...event.tool_call,
          started_at: move(event.tool_call.started_at) ?? "",
          completed_at: move(event.tool_call.completed_at),
        },
      };
    }
    return event;
  });
}

function buildHistory(thread: ThreadSummary): Event[] {
  const events: Event[] = [];
  const turnId = `turn_${thread.thread_id}_1`;
  const user = userMessage(
    thread.thread_id,
    turnId,
    `msg_${thread.thread_id}_u0`,
    thread.thread_id === "thr_a"
      ? "The auth test fails on CI only. Fix it and add a regression test that pins the clock. Don’t change the public API."
      : thread.thread_id === "thr_b"
        ? "Add exponential backoff with jitter to the relay reconnect, and make sure a resumed stream does not replay events the client already applied."
        : `Work on ${thread.title.toLowerCase()} in ${thread.workspace_path}. Report what you find before changing files.`,
  );
  events.push(user);

  events.push({
    type: "turn_started",
    thread_id: thread.thread_id,
    turn_id: turnId,
    started_at: iso(-8_000),
  });

  if (thread.thread_id === "thr_a") {
    events.push(
      assistantMessage(
        thread.thread_id,
        turnId,
        `msg_${thread.thread_id}_a0`,
        "I’ll reproduce the CI-only failure first, then check how the test setup installs the fake clock.",
      ),
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_read",
          name: "Read",
          summary: "src/auth/session.test.ts",
          input: { file_path: "src/auth/session.test.ts" },
          output:
            '  1  import { describe, it, expect, beforeAll, vi } from "vitest";\n  2  import { createPool } from "../db/pool";\n  3  import { verifySession } from "./session";\n  …\n 41    it("expires at the boundary", async () => {\n 42      vi.advanceTimersByTime(30_000);\n (142 lines, showing 4)',
          started_at: iso(-7_900),
          completed_at: iso(-7_600),
        }),
      },
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_grep",
          name: "Search",
          summary: "useFakeTimers|Date.now  in src/ tests/",
          input: { pattern: "useFakeTimers|Date.now", path: "src/ tests/", output_mode: "content" },
          output:
            "src/auth/session.test.ts:12   vi.useFakeTimers();\nsrc/db/pool.ts:28              const openedAt = Date.now();\ntests/setup.ts:9               beforeAll(() => vi.useFakeTimers());",
          started_at: iso(-7_500),
          completed_at: iso(-7_300),
          stats: { kind: "matches", count: 3, unit: "matches" },
        }),
      },
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_setup",
          name: "Read",
          summary: "tests/setup.ts",
          input: { file_path: "tests/setup.ts" },
          output: "  9  beforeAll(() => vi.useFakeTimers());",
          started_at: iso(-7_200),
          completed_at: iso(-7_100),
        }),
      },
      assistantMessage(
        thread.thread_id,
        turnId,
        `msg_${thread.thread_id}_a1`,
        "The assertion isn’t the problem. `createPool()` in [/home/you/code/api/src/db/pool.ts:3](/home/you/code/api/src/db/pool.ts:3) reads `Date.now()` at import time, before `beforeAll` installs the fake clock, so the first session lookup races the timer advance on slower CI runners. The fake clock goes in at the top of [the test setup](/home/you/code/api/tests/setup.ts#L9).\n\n![Session lookup racing the timer advance](/tmp/rein-demo/auth-race.svg)",
      ),
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_edit_setup",
          name: "Edit",
          summary: "tests/setup.ts",
          input: {
            file_path: "tests/setup.ts",
            old_string: "beforeAll(() => vi.useFakeTimers());",
            new_string:
              'vi.useFakeTimers({ now: new Date("2026-01-01T00:00:00Z") });\nbeforeAll(() => vi.setSystemTime(Date.now()));',
          },
          output: "The file tests/setup.ts has been updated.",
          started_at: iso(-7_000),
          completed_at: iso(-6_500),
          stats: { kind: "diff", added: 4, removed: 1 },
        }),
      },
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_edit_test",
          name: "Edit",
          summary: "src/auth/session.test.ts",
          started_at: iso(-6_400),
          completed_at: iso(-6_000),
          stats: { kind: "diff", added: 11, removed: 2 },
        }),
      },
      // Claude's own subagents (ADR-155): one finished, one still working in
      // the background with a nested subagent of its own.
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_agent_scan",
          name: "Agent",
          summary: "Find every fake-timer setup",
          input: { description: "Find every fake-timer setup", subagent_type: "Explore" },
          started_at: iso(-7_200),
          completed_at: iso(-6_900),
        }),
      },
      {
        type: "native_subagent_updated",
        thread_id: thread.thread_id,
        turn_id: turnId,
        subagent: nativeSubagent({
          task_id: "agent_a_scan",
          tool_call_id: "tool_a_agent_scan",
          title: "Find every fake-timer setup",
          agent_type: "Explore",
          status: "completed",
          started_at: iso(-7_200),
          finished_at: iso(-6_900),
          tool_uses: 6,
          tokens: 18_400,
          summary:
            "Two places install fake timers: tests/setup.ts (global, before every file) and src/auth/session.test.ts (again, per test).",
        }),
      },
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_a_agent_repeat",
          name: "Agent",
          summary: "Repeat the auth suite until it fails",
          input: { description: "Repeat the auth suite until it fails", run_in_background: true },
          status: "completed",
          started_at: iso(-6_200),
          completed_at: iso(-6_150),
        }),
      },
      {
        type: "native_subagent_updated",
        thread_id: thread.thread_id,
        turn_id: turnId,
        subagent: nativeSubagent({
          task_id: "agent_a_repeat",
          tool_call_id: "tool_a_agent_repeat",
          title: "Repeat the auth suite until it fails",
          background: true,
          started_at: iso(-6_200),
          activity: "Running pnpm vitest --repeat 50",
          tool_uses: 3,
          tokens: 9_100,
        }),
      },
      {
        type: "native_subagent_updated",
        thread_id: thread.thread_id,
        turn_id: turnId,
        subagent: nativeSubagent({
          task_id: "agent_a_logs",
          title: "Collect the failing seeds",
          depth: 2,
          parent_task_id: "agent_a_repeat",
          started_at: iso(-5_000),
          activity: "Reading test output",
          tool_uses: 1,
          tokens: 2_300,
        }),
      },
      {
        type: "approval_requested",
        thread_id: thread.thread_id,
        turn_id: turnId,
        approval_id: "ap_a_1",
        subagent_id: null,
        kind: "command",
        prompt: "CI=1 pnpm vitest run --project auth --repeat 20",
        options: [],
      },
      { type: "agent_state_changed", thread_id: thread.thread_id, state: "awaiting_approval" },
    );
    return events;
  }

  if (thread.thread_id === "thr_b") {
    events.push(
      assistantMessage(
        thread.thread_id,
        turnId,
        `msg_${thread.thread_id}_a0`,
        "Starting with the session layer: the socket owns the transport, so backoff belongs one level up.",
      ),
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_b_grep",
          name: "Grep",
          summary: '"reconnect|since_seq"',
          input: { pattern: "reconnect|since_seq", path: "crates/" },
          stats: { kind: "matches", count: 11, unit: "matches" },
        }),
      },
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: toolCall({
          tool_call_id: "tool_b_read",
          name: "Read",
          summary: "crates/rein-transport/src/session.rs · 318 lines",
          input: { file_path: "crates/rein-transport/src/session.rs" },
          status: "running",
          completed_at: null,
          started_at: iso(-2_000),
        }),
      },
      {
        type: "message_delta",
        thread_id: thread.thread_id,
        turn_id: turnId,
        item_id: `msg_${thread.thread_id}_live`,
        text: "The backoff belongs in the client, not the socket: ",
      },
      { type: "agent_state_changed", thread_id: thread.thread_id, state: "running_tool" },
    );
    return events;
  }

  if (thread.thread_id === "thr_c") {
    events.push({ type: "agent_state_changed", thread_id: thread.thread_id, state: "queued" });
    return events;
  }

  if (thread.thread_id === "thr_f") {
    // A private secret card the agent is waiting on (ADR-151).
    events.push(
      assistantMessage(
        thread.thread_id,
        turnId,
        `msg_${thread.thread_id}_a0`,
        "The current pairing frames are in the design file, so I'll read them before drafting copy. That needs a Figma token.",
      ),
      {
        type: "secret_requested",
        thread_id: thread.thread_id,
        turn_id: turnId,
        request: {
          request_id: "sr_f_figma",
          label: "Figma personal access token",
          reason:
            "To read the pairing screen frames from the design file. Create one with read-only file access.",
          url: "https://www.figma.com/settings",
          fields: [{ name: "value", label: "Figma personal access token", secret: true }],
          delivery: "file",
          created_at: iso(-30_000),
          expires_at: iso(9 * 60_000),
        },
      },
    );
    return events;
  }

  // A reply with math and an MCP App under its tool call (ADR-149).
  if (thread.thread_id === "thr_i") {
    events[0] = userMessage(
      thread.thread_id,
      turnId,
      `msg_${thread.thread_id}_u0`,
      "Which harness used the most tokens this week? Chart it.",
    );
    events.push(
      assistantMessage(
        thread.thread_id,
        turnId,
        `msg_${thread.thread_id}_a0`,
        "I grouped this week’s usage events by harness and charted the totals.",
      ),
      {
        type: "tool_call",
        thread_id: thread.thread_id,
        turn_id: turnId,
        tool_call: demoAppToolCall(
          toolCall({
            tool_call_id: DEMO_APP_TOOL_CALL_ID,
            name: `mcp__rein__${DEMO_APP_SERVER}__bar_chart`,
            summary: "Tokens by harness, this week",
          }),
        ),
      },
      assistantMessage(thread.thread_id, turnId, `msg_${thread.thread_id}_a1`, DEMO_MATH_REPLY),
      {
        type: "turn_completed",
        thread_id: thread.thread_id,
        turn_id: turnId,
        usage: thread.usage,
        status: "completed",
      },
      { type: "agent_state_changed", thread_id: thread.thread_id, state: "done" },
    );
    return events;
  }

  events.push(
    assistantMessage(
      thread.thread_id,
      turnId,
      `msg_${thread.thread_id}_a0`,
      thread.tab === "working"
        ? "I'm reading the relevant files before proposing a change. The workspace is clean and no tool has written anything yet."
        : "The change is in place and the checks pass. I left the branch clean and did not commit.",
    ),
  );

  if (thread.tab !== "working") {
    events.push({
      type: "tool_call",
      thread_id: thread.thread_id,
      turn_id: turnId,
      tool_call: toolCall({
        tool_call_id: `tool_${thread.thread_id}_test`,
        name: "Bash",
        summary: thread.tab === "done" ? "pnpm test --filter session" : "pnpm lint · no findings",
        ...(thread.tab === "done" ? { stats: { kind: "tests", passed: 48, failed: 0 } } : {}),
      }),
    });
    events.push({
      type: "turn_completed",
      thread_id: thread.thread_id,
      turn_id: turnId,
      usage: thread.usage,
      status: "completed",
      changes: turnChanges(thread.thread_id, turnId),
    });
    events.push({
      type: "agent_state_changed",
      thread_id: thread.thread_id,
      state: "done",
    });
  }

  return events;
}

/** Two usage records added, as the daemon merges a finished turn into a thread. */
function addUsage(left: Usage, right: Usage): Usage {
  const generation = left.generation_ms + right.generation_ms;
  const output = left.output_tokens + right.output_tokens;
  return {
    ...left,
    input_tokens: left.input_tokens + right.input_tokens,
    output_tokens: output,
    cached_input_tokens: left.cached_input_tokens + right.cached_input_tokens,
    cost_micros: left.cost_micros + right.cost_micros,
    duration_ms: left.duration_ms + right.duration_ms,
    generation_ms: generation,
    tps: generation > 0 ? Math.round((output * 1000) / generation) : left.tps,
  };
}

/**
 * The context a mock thread holds: its own figure, else a share of what it
 * billed. Every request re-reads the conversation, so the billed total is
 * always above the context; a demo that showed less would mislead.
 */
function mockContextTokens(input: { usage?: Usage; contextTokens?: number }): number {
  if (input.contextTokens !== undefined) return input.contextTokens;
  const billed = input.usage
    ? input.usage.input_tokens + input.usage.output_tokens
    : DEFAULT_THREAD_USAGE.input_tokens + DEFAULT_THREAD_USAGE.output_tokens;
  return Math.min(12_400, Math.round(billed * 0.6));
}

/** The fill the daemon derives from the tokens held and the window (ADR-079). */
function mockContextFill(tokens: number, window: number | null): number | null {
  if (window === null || window <= 0) return null;
  return Math.min(100, Math.floor((tokens / window) * 100));
}

function summary(input: {
  id: string;
  host: string;
  harness: HarnessKind;
  title: string;
  model: string;
  tab: ThreadSummary["tab"];
  state: AgentState;
  workspace?: string;
  branch?: string;
  pinned?: boolean;
  snoozedMs?: number;
  lastActivityMs: number;
  unread?: boolean;
  needsAttention?: boolean;
  usage?: Usage;
  /** When auto-resume will retry, for rate-limited rows (ADR-024). */
  resumeAtMs?: number;
  limitResetAtMs?: number;
  ttftMs?: number;
  contextWindow?: number;
  /** Tokens the conversation holds, for the context meter. */
  contextTokens?: number;
}): ThreadSummary {
  const base: ThreadSummary = {
    thread_id: input.id,
    parent_thread_id: null,
    host: input.host,
    harness: input.harness,
    title: input.title,
    workspace_path: input.workspace ?? "/home/you/code/api",
    ...(input.branch ? { branch: input.branch } : {}),
    model: input.model,
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: input.tab,
    placed_by_user: false,
    pinned: input.pinned ?? false,
    snoozed_until: input.snoozedMs ? iso(input.snoozedMs) : null,
    // A small buffer keeps `relativeAge` rounding to the seeded minute even
    // when the store snapshots `now` a few milliseconds before the seed.
    last_activity: iso(-input.lastActivityMs - 5_000),
    agent_state: input.state,
    usage: input.usage ?? DEFAULT_THREAD_USAGE,
    needs_attention: input.needsAttention ?? false,
    pending_guest_requests: 0,
    unread: input.unread ?? false,
    resume_at: input.resumeAtMs === undefined ? null : iso(input.resumeAtMs),
    rewind: "handoff",
    file_rewind: false,
    ttft_ms: input.ttftMs ?? 640,
    context_window: input.contextWindow ?? 200_000,
    context_tokens: mockContextTokens(input),
    context_fill_percent: mockContextFill(mockContextTokens(input), input.contextWindow ?? 200_000),
    limit:
      input.limitResetAtMs === undefined
        ? null
        : {
            harness: input.harness,
            reset_at: iso(input.limitResetAtMs),
            message: "Weekly limit reached. Auto-resume is armed.",
          },
    queued_count: 0,
    queue_revision: 0,
    ...(input.state === "thinking" ? { active_turn_id: `turn_${input.id}` } : {}),
    steer: input.harness === "codex",
  };
  // ADR-056 fields, as a current daemon sends them. A raised hand is not
  // Working (T3's predicate), so an approval waits in Active.
  const lastActivity = -input.lastActivityMs - 5_000;
  const working =
    input.tab === "working" &&
    (input.state === "queued" ||
      (workingAgentState(input.state) && input.state !== "awaiting_approval"));
  const stored: ThreadSummary = {
    ...base,
    working,
    created_at: iso(lastActivity - 3_600_000),
    last_user_message_at: iso(lastActivity - 60_000),
    last_turn_requested_at: iso(lastActivity - 60_000),
    ...(input.state === "done" ? { last_turn_completed_at: iso(lastActivity) } : {}),
    ...(input.tab === "settled"
      ? { settled_override: "settled" as const, settled_at: iso(lastActivity) }
      : {}),
    ...(input.pinned ? { pinned_at: iso(lastActivity - 1_800_000) } : {}),
    ...(input.snoozedMs ? { snooze_until: iso(input.snoozedMs), snoozed_at: iso(-60_000) } : {}),
  };
  return { ...stored, section: mockSection(stored) };
}

function buildThreads(scenario: string): Map<string, MockThread> {
  const map = new Map<string, MockThread>();
  if (scenario === "empty" || scenario === "nohosts") return map;

  const seeds: ThreadSummary[] = [
    summary({
      id: "thr_a",
      host: "atlas",
      harness: "claude_code",
      title: "Fix flaky auth test",
      model: "mock-claude-a",
      tab: "working",
      state: "awaiting_approval",
      branch: "rein/fix-flaky-auth",
      lastActivityMs: 2 * 60_000,
      needsAttention: true,
      usage: TOTAL_USAGE,
    }),
    summary({
      id: "thr_b",
      host: "orion",
      harness: "codex",
      title: "Ship relay retry with backoff",
      model: "mock-codex-a",
      tab: "working",
      state: "running_tool",
      branch: "rein/relay-backoff",
      workspace: "/home/you/code/rein-connect",
      lastActivityMs: 18 * 60_000,
      usage: usage(98_000, 11_200, 184_000, 214_000),
    }),
    summary({
      id: "thr_c",
      host: "atlas-wsl",
      harness: "opencode",
      title: "Audit dependency tree",
      model: "mock-claude-a",
      tab: "working",
      state: "queued",
      workspace: "/home/you/code/web",
      lastActivityMs: 4 * 60_000,
      usage: usage(31_000, 6_200, 74_000, 58_000),
    }),
    summary({
      id: "thr_d",
      host: "orion",
      harness: "codex",
      title: "Migrate session store to Redis",
      model: "mock-codex-a",
      tab: "working",
      state: "rate_limited",
      workspace: "/home/you/code/rein",
      lastActivityMs: HOUR,
      usage: usage(44_000, 9_800, 96_000, 81_000),
      resumeAtMs: 35 * 60_000,
      limitResetAtMs: 35 * 60_000,
    }),
    summary({
      id: "thr_e",
      host: "buildbox",
      harness: "codex",
      title: "Parse WSL distro hosts",
      model: "mock-codex-b",
      tab: "working",
      state: "unreachable",
      workspace: "/home/you/code/rein",
      lastActivityMs: 3 * HOUR,
      usage: usage(18_400, 3_100, 38_000, 22_000),
    }),
    summary({
      id: "thr_f",
      host: "orion",
      harness: "antigravity",
      title: "Draft pairing screen copy",
      model: "mock-gemini-a",
      tab: "working",
      // Waiting on its secret card, like a question (ADR-151).
      state: "awaiting_approval",
      needsAttention: true,
      workspace: "/home/you/code/rein",
      lastActivityMs: 6 * 60_000,
      usage: usage(12_400, 2_800, 31_000, 26_000),
    }),
    summary({
      id: "thr_g",
      host: "orion",
      harness: "opencode",
      title: "Update PR template",
      model: "mock-claude-a",
      tab: "done",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: HOUR,
      unread: true,
      usage: usage(9_800, 2_200, 31_000, 18_000),
    }),
    summary({
      id: "thr_h",
      host: "atlas",
      harness: "claude_code",
      title: "Bump xterm to 5.5 and fix resize",
      model: "mock-claude-a",
      tab: "done",
      state: "done",
      workspace: "/home/you/code/desktop",
      lastActivityMs: 3 * HOUR,
      unread: true,
      // A long conversation, so the meter shows how it reads near the top.
      // Each request re-read it, so it billed far more than it holds.
      usage: usage(486_000, 24_900, 1_260_000, 1_380_000),
      contextTokens: 158_000,
    }),
    summary({
      id: "thr_i",
      host: "atlas",
      harness: "claude_code",
      title: "Index usage events by harness",
      model: "mock-claude-a",
      tab: "done",
      state: "rate_limited",
      workspace: "/home/you/code/rein",
      lastActivityMs: 5 * HOUR,
      needsAttention: true,
      usage: usage(52_000, 11_200, 98_000, 74_000),
    }),
    summary({
      id: "thr_j",
      host: "atlas",
      harness: "claude_code",
      title: "Add DPoP proof to device pairing",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 2 * DAY,
      usage: usage(38_000, 7_400, 82_000, 55_000),
    }),
    summary({
      id: "thr_k",
      host: "orion",
      harness: "codex",
      title: "Rename harness instance ids",
      model: "mock-codex-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 2 * DAY + 3 * HOUR,
      usage: usage(21_000, 5_600, 61_000, 39_000),
    }),
    summary({
      id: "thr_l",
      host: "atlas",
      harness: "claude_code",
      title: "Write CLIProxyAPI probe tests",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 3 * DAY,
      usage: usage(28_400, 4_900, 71_000, 41_000),
    }),
    summary({
      id: "thr_m",
      host: "orion",
      harness: "antigravity",
      title: "Fix terminal paste on Android",
      model: "mock-gemini-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 3 * DAY + 5 * HOUR,
      usage: usage(15_800, 2_400, 44_000, 24_000),
    }),
    summary({
      id: "thr_n",
      host: "atlas-wsl",
      harness: "opencode",
      title: "Document OrbitID device grant",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 4 * DAY,
      usage: usage(19_600, 3_900, 52_000, 33_000),
    }),
    summary({
      id: "thr_o",
      host: "atlas",
      harness: "codex",
      title: "Stream backpressure for relay",
      model: "mock-codex-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein-connect",
      lastActivityMs: 5 * DAY,
      usage: usage(33_200, 8_100, 88_000, 69_000),
    }),
    summary({
      id: "thr_p",
      host: "atlas",
      harness: "claude_code",
      title: "Golden tests for blobatar seeds",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 6 * DAY,
      usage: usage(24_800, 5_100, 66_000, 47_000),
    }),
    summary({
      id: "thr_q",
      host: "orion",
      harness: "codex",
      title: "Retry pairing on expired QR",
      model: "mock-codex-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 7 * DAY,
      usage: usage(17_200, 3_300, 49_000, 28_000),
    }),
    summary({
      id: "thr_r",
      host: "atlas",
      harness: "claude_code",
      title: "Split connection store from UI state",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 8 * DAY,
      usage: usage(41_600, 9_200, 99_000, 83_000),
    }),
    summary({
      id: "thr_s",
      host: "atlas",
      harness: "claude_code",
      title: "Guard tool output against ANSI",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 9 * DAY,
      usage: usage(26_400, 4_700, 62_000, 44_000),
    }),
    summary({
      id: "thr_t",
      host: "atlas-wsl",
      harness: "opencode",
      title: "Normalize WSL distro labels",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 10 * DAY,
      usage: usage(14_200, 2_600, 37_000, 21_000),
    }),
    summary({
      id: "thr_u",
      host: "orion",
      harness: "codex",
      title: "Cache device keys per host",
      model: "mock-codex-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 11 * DAY,
      usage: usage(23_800, 4_200, 58_000, 36_000),
    }),
    summary({
      id: "thr_v",
      host: "atlas",
      harness: "claude_code",
      title: "Preserve scroll on tab switch",
      model: "mock-claude-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 12 * DAY,
      usage: usage(22_600, 4_000, 54_000, 37_000),
    }),
    summary({
      id: "thr_y",
      host: "atlas-wsl",
      harness: "codex",
      title: "Trim pairing QR payload",
      model: "mock-codex-a",
      tab: "settled",
      state: "done",
      workspace: "/home/you/code/rein",
      lastActivityMs: 13 * DAY,
      usage: usage(18_200, 3_600, 47_000, 29_000),
    }),
    summary({
      id: "thr_w",
      host: "atlas",
      harness: "claude_code",
      title: "Pin the Tauri sidecar build",
      model: "mock-codex-a",
      tab: "working",
      state: "idle",
      workspace: "/home/you/code/desktop",
      snoozedMs: 16 * HOUR,
      lastActivityMs: 4 * HOUR,
      usage: usage(15_800, 2_400, 44_000, 24_000),
    }),
    summary({
      id: "thr_x",
      host: "buildbox",
      harness: "claude_code",
      title: "Re-run the Windows installer check",
      model: "mock-claude-a",
      tab: "working",
      state: "idle",
      workspace: "/home/you/code/desktop",
      snoozedMs: 3 * HOUR,
      lastActivityMs: 6 * HOUR,
      usage: usage(28_400, 4_900, 71_000, 41_000),
    }),
  ];

  // Demo mode (ADR-069) shows one computer and one project with a handful of
  // threads: one waiting for approval, one finished and unread, a few settled.
  const shown =
    scenario === DEMO_SCENARIO
      ? seeds
          .filter((thread) => DEMO_THREAD_IDS.has(thread.thread_id))
          .map((thread) => ({ ...thread, workspace_path: DEMO_PROJECT.path }))
      : seeds;
  for (const thread of shown) {
    const group = scenario === GROUPS_SCENARIO ? MOCK_GROUPS[thread.thread_id] : undefined;
    const pinned = scenario === GROUPS_SCENARIO && MOCK_GROUP_PINS.has(thread.thread_id);
    const summary: ThreadSummary = group
      ? {
          ...thread,
          group,
          ...(pinned
            ? {
                pinned: true,
                pinned_at: new Date(Date.now() - 3_600_000).toISOString(),
                section: "pinned" as const,
              }
            : {}),
        }
      : thread;
    map.set(thread.thread_id, {
      summary: withMockGoal(withMockSuggestion(summary)),
      events: historyFor(summary),
      wire: [],
    });
  }
  return map;
}

/** Demo threads that run dev servers (ADR-158). */
const DEMO_SERVER_THREADS = new Set(["thr_a", "thr_b"]);
/**
 * `?scenario=groups` (ADR-145): Thread groups is on, and a few threads are in
 * groups, one of them spanning atlas and orion (`&computers=1` connects each
 * as its own computer).
 */
const GROUPS_SCENARIO = "groups";
const MOCK_GROUP_RELAY = {
  id: "grp_mock_relay",
  name: "Relay hardening",
  named_at: new Date(Date.now() - 3 * 86_400_000).toISOString(),
};
const MOCK_GROUP_PAIRING = {
  id: "grp_mock_pairing",
  name: "Pairing polish",
  named_at: new Date(Date.now() - 2 * 86_400_000).toISOString(),
};
function mockMember(group: typeof MOCK_GROUP_RELAY, joinedHoursAgo: number) {
  return { ...group, joined_at: new Date(Date.now() - joinedHoursAgo * 3_600_000).toISOString() };
}
const MOCK_GROUP_TERMINAL = {
  id: "grp_mock_terminal",
  name: "Terminal fixes",
  named_at: new Date(Date.now() - 5 * 86_400_000).toISOString(),
};
const MOCK_GROUP_DOCS = {
  id: "grp_mock_docs",
  name: "Docs sweep",
  named_at: new Date(Date.now() - 9 * 86_400_000).toISOString(),
};
const MOCK_GROUPS: Record<string, ReturnType<typeof mockMember>> = {
  thr_b: mockMember(MOCK_GROUP_RELAY, 30),
  thr_d: mockMember(MOCK_GROUP_RELAY, 26),
  thr_a: mockMember(MOCK_GROUP_RELAY, 20),
  thr_o: mockMember(MOCK_GROUP_RELAY, 12),
  thr_f: mockMember(MOCK_GROUP_PAIRING, 9),
  thr_j: mockMember(MOCK_GROUP_PAIRING, 8),
  thr_q: mockMember(MOCK_GROUP_PAIRING, 4),
  thr_h: mockMember(MOCK_GROUP_TERMINAL, 40),
  thr_m: mockMember(MOCK_GROUP_TERMINAL, 38),
  // Every thread settled: the group is listed nowhere until one is reopened.
  thr_n: mockMember(MOCK_GROUP_DOCS, 200),
  thr_p: mockMember(MOCK_GROUP_DOCS, 190),
};
/** The groups scenario pins these, so a group heading shows in Pinned. */
const MOCK_GROUP_PINS = new Set(["thr_h"]);

const DEMO_THREAD_IDS = new Set(["thr_a", "thr_h", "thr_j", "thr_l", "thr_p"]);

/**
 * What the demo's harnesses predict next after a finished turn (ADR-143):
 * the follow-ups a person would plausibly type, one per finished thread.
 */
const MOCK_SUGGESTIONS: Record<string, string> = {
  thr_h: "Run the terminal tests on Windows too",
  thr_j:
    "Add a test that replays an old DPoP proof after the nonce rotates, and check that both the desktop and the phone refuse it",
};
const MOCK_FOLLOW_UPS = [
  "Run the full test suite",
  "Commit this and open a pull request",
  "Add a test for the edge case you mentioned",
];

/**
 * The demo's goals (ADR-144): the Codex thread retrying the relay works
 * toward one that rein drives, three turns in.
 */
function withMockGoal(thread: ThreadSummary): ThreadSummary {
  if (thread.thread_id !== "thr_b") return thread;
  const setAt = new Date(Date.now() - 40 * 60_000).toISOString();
  return {
    ...thread,
    goal: {
      objective: "Relay retries survive a dropped connection and every relay test passes",
      status: "active",
      driver: "rein",
      turns: 3,
      turn_cap: 20,
      set_at: setAt,
      updated_at: new Date(Date.now() - 2 * 60_000).toISOString(),
    },
  };
}

/** Who would drive a goal on a harness, as the daemon decides it (ADR-144). */
function mockGoalSupport(harness: HarnessKind): GoalSupport | null {
  if (harness === "claude_code") return { driver: "harness", pause: false };
  if (harness === "codex" || harness === "opencode") return { driver: "rein", pause: true };
  return null;
}

/** A finished Claude Code or Codex thread's suggested next prompt, as a daemon would offer it. */
function withMockSuggestion(thread: ThreadSummary): ThreadSummary {
  const text = MOCK_SUGGESTIONS[thread.thread_id];
  if (!text || thread.agent_state !== "done") return thread;
  return { ...thread, suggested_prompt: { text, turn_id: `turn_${thread.thread_id}_last` } };
}
const DEMO_PROJECT: Project = {
  id: "prj_demo",
  host: "atlas",
  path: "/home/you/code/demo-app",
  name: "demo-app",
  created_at: new Date(Date.now() - 7 * 86_400_000).toISOString(),
  git: true,
};

function buildHosts(scenario: string): HostSummary[] {
  if (scenario === "nohosts") return [];
  // A fresh install: this machine and nothing else, so the sidebar footer
  // reads "atlas" the way the empty-state design does. Demo mode has one
  // computer too.
  const only = scenario === "empty" || scenario === DEMO_SCENARIO ? ["atlas"] : null;
  return allMockHosts().filter((host) => only === null || only.includes(host.host_id));
}

function allMockHosts(): HostSummary[] {
  return [
    {
      host_id: "atlas",
      name: "atlas",
      platform: "linux",
      online: true,
      last_seen: iso(-2_000),
      harnesses: ["claude_code", "codex", "opencode"],
      latency_ms: 12,
      path: "direct",
      enabled: true,
    },
    {
      host_id: "orion",
      name: "orion",
      platform: "macos",
      online: true,
      last_seen: iso(-9_000),
      harnesses: ["codex", "claude_code"],
      latency_ms: 42,
      path: "relay",
      enabled: true,
    },
    {
      host_id: "atlas-wsl",
      name: "Ubuntu-24.04",
      platform: "wsl:Ubuntu 24.04",
      online: true,
      last_seen: iso(-1_000),
      harnesses: ["codex", "opencode"],
      latency_ms: 18,
      path: "direct",
      enabled: true,
    },
    {
      host_id: "buildbox",
      name: "buildbox",
      platform: "linux",
      online: false,
      last_seen: iso(-3 * HOUR - 60_000),
      harnesses: ["claude_code", "antigravity"],
      latency_ms: null,
      path: null,
      enabled: true,
    },
  ];
}

// ---------------------------------------------------------------------------
// Settings → Tools seeds
// ---------------------------------------------------------------------------

const MOCK_HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

function mcpServer(
  view: Omit<McpServerView, "id" | "updated_at" | "apps_enabled"> & {
    updated_at?: string;
    apps_enabled?: boolean;
  },
): McpServerView {
  return {
    id: `srv_${view.name.replace(/[^a-z0-9]+/gi, "_")}`,
    updated_at: iso(-2 * DAY),
    apps_enabled: true,
    ...view,
  };
}

function buildMcpServers(): McpServerView[] {
  return [
    mcpServer({
      name: "playwright",
      transport: {
        type: "http",
        url: "http://127.0.0.1:8931/mcp",
        header_keys: ["Authorization"],
      },
      tags: ["browser", "e2e"],
      enabled: {
        by_harness: [
          { harness: "claude_code", enabled: true },
          { harness: "codex", enabled: true },
          { harness: "opencode", enabled: false },
        ],
        by_machine: [{ machine: "orion", enabled: true }],
      },
      status: "ready",
      tool_count: 21,
      last_error: "orion already has a server named playwright with a different configuration.",
      runs_on: null,
      shared_to: ["orion"],
      imported_from: "user",
    }),
    mcpServer({
      name: "linear",
      transport: { type: "http", url: "http://127.0.0.1:8932/mcp", header_keys: [] },
      tags: ["issues"],
      enabled: {
        by_harness: [
          { harness: "claude_code", enabled: true },
          { harness: "codex", enabled: true },
        ],
        by_machine: [],
      },
      status: "ready",
      tool_count: 8,
      last_error: null,
      runs_on: null,
      shared_to: [],
      imported_from: "user",
      sync: { from_machine: "orion", waiting: false, held_back: false },
    }),
    // Synced from another computer; its secrets have not arrived yet
    // (ADR-136), so it does not run here.
    mcpServer({
      name: "notion",
      transport: {
        type: "http",
        url: "https://mcp.notion.test/mcp",
        header_keys: ["Authorization"],
      },
      tags: ["docs"],
      enabled: { by_harness: [], by_machine: [] },
      status: "waiting",
      tool_count: 0,
      last_error: null,
      runs_on: null,
      shared_to: [],
      imported_from: null,
      sync: { from_machine: "orion", waiting: true, held_back: false },
    }),
    mcpServer({
      name: "postgres-dev",
      transport: {
        type: "stdio",
        command: "mcp-postgres",
        args: ["--readonly"],
        cwd: null,
        env_keys: ["DATABASE_URL"],
      },
      tags: ["database"],
      enabled: {
        by_harness: [{ harness: "codex", enabled: true }],
        by_machine: [],
      },
      status: "remote",
      tool_count: 6,
      last_error: null,
      runs_on: "orion",
      shared_to: [],
      imported_from: "orion",
    }),
    mcpServer({
      name: "sentry",
      transport: { type: "http", url: "http://127.0.0.1:8933/mcp", header_keys: [] },
      tags: ["observability"],
      enabled: {
        by_harness: [
          { harness: "claude_code", enabled: true },
          { harness: "codex", enabled: false },
          { harness: "opencode", enabled: false },
        ],
        by_machine: [],
      },
      status: "error",
      tool_count: 1,
      last_error: "Health check failed: connection refused on 127.0.0.1:8933.",
      runs_on: null,
      shared_to: [],
      imported_from: "user",
    }),
    mcpServer({
      name: "github",
      transport: {
        type: "stdio",
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-github"],
        cwd: null,
        env_keys: ["GITHUB_TOKEN"],
      },
      tags: ["source"],
      enabled: {
        by_harness: [
          { harness: "claude_code", enabled: true },
          { harness: "codex", enabled: true },
          { harness: "opencode", enabled: false },
        ],
        by_machine: [],
      },
      status: "stopped",
      tool_count: 4,
      last_error: "GITHUB_TOKEN is not configured on atlas.",
      runs_on: null,
      shared_to: [],
      imported_from: "claude_code",
    }),
    // A server whose tool renders an MCP App (ADR-149).
    mcpServer({
      name: DEMO_APP_SERVER,
      transport: {
        type: "stdio",
        command: "mcp-charts",
        args: [],
        cwd: null,
        env_keys: [],
      },
      tags: ["apps"],
      enabled: { by_harness: [], by_machine: [] },
      status: "ready",
      tool_count: 2,
      last_error: null,
      runs_on: null,
      shared_to: [],
      imported_from: "user",
    }),
  ];
}

const MOCK_MCP_TOOLS: Record<string, McpToolInfo[]> = {
  playwright: [
    tool("playwright", "open_page", "Open a URL and return the page state.", true),
    tool("playwright", "click", "Click an element by accessible name.", false),
    tool("playwright", "screenshot", "Capture the current viewport.", true),
    tool("playwright", "snapshot", "Return an accessibility snapshot.", true),
    tool("playwright", "fill", "Fill an input field.", false),
  ],
  linear: [
    tool("linear", "list_issues", "List issues for a team or project.", true),
    tool("linear", "create_issue", "Create an issue with a title and body.", false),
    tool("linear", "comment", "Add a comment to an issue.", false),
  ],
  "postgres-dev": [
    tool("postgres-dev", "query", "Run a read-only SQL query.", true),
    tool("postgres-dev", "tables", "List tables in the current schema.", true),
  ],
  sentry: [tool("sentry", "list_projects", "List projects the token can read.", true)],
  github: [
    tool("github", "search_issues", "Search issues and pull requests.", true),
    tool("github", "get_file", "Read a file from a repository.", true),
    tool("github", "create_pr", "Open a pull request.", false),
  ],
};

function tool(server: string, name: string, description: string, readOnly: boolean): McpToolInfo {
  return {
    name: `${server}__${name}`,
    server,
    tool: name,
    description,
    input_schema: { type: "object", properties: {} },
    read_only: readOnly,
  };
}

function install(
  name: string,
  harness: HarnessKind,
  version: string | null,
  options: { missing?: boolean; enabled?: boolean; managed?: boolean } = {},
): SkillInstallState {
  const suffix =
    harness === "claude_code"
      ? ".claude/skills"
      : harness === "codex"
        ? ".codex/skills"
        : harness === "opencode"
          ? ".config/opencode/skills"
          : ".gemini/antigravity/skills";
  const installed = !options.missing && version !== null;
  const path = installed ? `~/${suffix}/${name}` : null;
  const managed = installed && (options.managed ?? true);
  return {
    harness,
    installed,
    managed,
    enabled: options.enabled ?? installed,
    version: installed ? version : null,
    path,
    from: path
      ? {
          path,
          kind: "copy",
          owner: managed ? "rein" : "other",
          version,
          modified_at: null,
          harnesses: [harness],
        }
      : null,
    seen: installed ? 1 : 0,
    copy_fallback: false,
  };
}

function skillInstalls(
  name: string,
  version: string,
  options: {
    disabled?: HarnessKind[];
    missing?: HarnessKind[];
    versions?: Partial<Record<HarnessKind, string>>;
  } = {},
): SkillInstallState[] {
  return MOCK_HARNESSES.map((harness) =>
    install(name, harness, options.versions?.[harness] ?? version, {
      ...(options.missing?.includes(harness) ? { missing: true } : {}),
      enabled: !options.disabled?.includes(harness),
    }),
  );
}

function buildSkillInventory(): SkillInventory {
  const rows: Array<{
    name: string;
    description: string;
    version: string;
    source: SkillSource;
    bytes: number;
    installs: SkillInstallState[];
    conflicts?: number;
  }> = [
    {
      name: "browser",
      description: "Drive the in-app browser: open pages, click, type and screenshot.",
      version: "3f6a1c9",
      source: { type: "local_folder", path: "~/code/rein/skills/browser" },
      bytes: 18_240,
      installs: skillInstalls("browser", "3f6a1c9"),
    },
    {
      name: "docs",
      description: "Read and edit shared documents without losing comments.",
      version: "9b2e4d8",
      source: {
        type: "git",
        url: "git@github.com:acme/skills.git",
        commit: "9b2e4d8a6c1f",
        subdir: "docs",
      },
      bytes: 22_100,
      installs: skillInstalls("docs", "9b2e4d8", {
        versions: { codex: "1d7f0a2" },
      }),
      conflicts: 1,
    },
    {
      name: "pdf",
      description: "Read, split, merge and fill PDF files.",
      version: "a4c8e21",
      source: { type: "harness_dir", harness: "claude_code", path: "~/.claude/skills/pdf" },
      bytes: 41_600,
      installs: skillInstalls("pdf", "a4c8e21"),
    },
    {
      name: "pptx",
      description: "Build and edit presentations as real PowerPoint files.",
      version: "6c1d9f4",
      source: { type: "local_folder", path: "~/code/rein/skills/pptx" },
      bytes: 35_800,
      installs: skillInstalls("pptx", "6c1d9f4"),
    },
    {
      name: "xlsx",
      description: "Work with spreadsheets: formulas, formatting and charts.",
      version: "e8a3b70",
      source: { type: "local_folder", path: "~/code/rein/skills/xlsx" },
      bytes: 33_200,
      installs: skillInstalls("xlsx", "e8a3b70", { disabled: ["opencode"] }),
    },
    {
      name: "impeccable",
      description: "Review and shape interfaces against a craft floor.",
      version: "2f7c5a1",
      source: { type: "local_folder", path: "~/code/rein/skills/impeccable" },
      bytes: 27_400,
      installs: skillInstalls("impeccable", "2f7c5a1"),
    },
    {
      name: "find-skills",
      description: "Discover installable skills for a task.",
      version: "7d4b9e2",
      source: { type: "connect", skill_id: "skl_find_skills", version: "7d4b9e2" },
      bytes: 12_800,
      installs: skillInstalls("find-skills", "7d4b9e2", { missing: ["antigravity"] }),
    },
    {
      name: "deep-research",
      description: "Research across sources and synthesize a narrative report.",
      version: "c5e0a17",
      source: {
        type: "git",
        url: "https://github.com/acme/research-skills",
        commit: "c5e0a17",
        subdir: null,
      },
      bytes: 29_700,
      installs: skillInstalls("deep-research", "c5e0a17", { disabled: ["codex"] }),
    },
    {
      name: "skill-creator",
      description: "Author, test and benchmark new skills.",
      version: "1a9f3c6",
      source: { type: "local_folder", path: "~/code/rein/skills/skill-creator" },
      bytes: 24_900,
      installs: skillInstalls("skill-creator", "1a9f3c6", { missing: ["opencode", "antigravity"] }),
    },
  ];

  return {
    skills: rows.map((row) => ({
      id: `skl_${row.name.replace(/-/g, "_")}`,
      name: row.name,
      description: row.description,
      version: row.version,
      source: row.source,
      total_bytes: row.bytes,
      updated_at: iso(-DAY - row.bytes),
      installs: row.installs,
      conflicts: row.conflicts ?? 0,
      skills_sh: null,
    })),
    harnesses: [
      {
        harness: "claude_code",
        detected: true,
        user_root: "~/.claude/skills",
        project_root: ".claude/skills",
        also_reads: [],
        reads: ["~/.claude/skills"],
      },
      {
        harness: "codex",
        detected: true,
        user_root: "~/.codex/skills",
        project_root: ".codex/skills",
        also_reads: [],
        reads: ["~/.codex/skills", "~/.agents/skills"],
      },
      {
        harness: "opencode",
        detected: true,
        user_root: "~/.config/opencode/skills",
        project_root: ".opencode/skills",
        also_reads: ["claude_code"],
        reads: ["~/.config/opencode/skills", "~/.claude/skills", "~/.agents/skills"],
      },
      {
        harness: "antigravity",
        detected: false,
        user_root: null,
        project_root: null,
        also_reads: [],
        reads: [],
      },
    ],
    sync: mockSyncStatus(),
    managed: false,
    managed_labs: false,
    disabled: [],
    shared_root: "~/.agents/skills",
    links: true,
    // One skill Codex loads twice, as the duplicate section shows it.
    duplicates: [
      {
        name: "find-skills",
        skill_id: "skl_find_skills",
        harnesses: ["codex"],
        same_version: false,
        places: [
          {
            path: "~/.agents/skills/find-skills",
            kind: "shared",
            owner: "skills_sh",
            version: "4e572d0",
            modified_at: iso(-DAY),
            harnesses: ["codex", "opencode"],
          },
          {
            path: "~/.codex/skills/find-skills",
            kind: "copy",
            owner: "rein",
            version: "81cdc0a",
            modified_at: iso(-DAY * 5),
            harnesses: ["codex"],
          },
        ],
      },
    ],
    twins: [],
  };
}

function buildSkillConflicts(): SkillConflict[] {
  return [
    {
      id: "cnf_docs_1",
      skill_id: "skl_docs",
      name: "docs",
      local_version: "9b2e4d8",
      remote_version: "f1a7c30",
      reason: "a different version already uses this name",
      detected_at: iso(-HOUR),
    },
  ];
}

function mockSyncStatus(): SkillSyncStatus {
  return {
    state: "synced",
    last_sync: iso(-2 * HOUR),
    pushed: 2,
    pulled: 1,
    conflicts: 1,
    etag: "mock-etag-7",
    message: null,
    hint: null,
  };
}

/**
 * What a scan of the harness folders finds. `imported` names are in the
 * registry already (so they read as duplicates); `adopted` paths carry rein's
 * marker after an import with `manage`.
 */
function buildSkillImportPreview(
  imported: ReadonlySet<string> = new Set(),
  adopted: ReadonlySet<string> = new Set(),
): SkillImportPreview {
  const found = [
    {
      id: "cand_release_notes",
      name: "release-notes",
      description: "Draft release notes from merged pull requests.",
      version: "b7e2d41",
      source_path: "~/.claude/skills/release-notes",
      harness: "claude_code" as const,
      conflict: null,
      duplicate: imported.has("release-notes"),
    },
    {
      id: "cand_changelog",
      name: "changelog",
      description: "Keep CHANGELOG.md in step with tagged releases.",
      version: "4c90aa2",
      source_path: "~/.claude/skills/changelog",
      harness: "claude_code" as const,
      conflict: null,
      duplicate: imported.has("changelog"),
    },
    {
      id: "cand_pdf",
      name: "pdf",
      description: "Read, split, merge and fill PDF files.",
      version: "a4c8e21",
      source_path: "~/.codex/skills/pdf",
      harness: "codex" as const,
      conflict: null,
      duplicate: true,
    },
    {
      id: "cand_browser",
      name: "browser",
      description: "Drive the in-app browser: open pages, click, type and screenshot.",
      version: "3f6a1c0",
      source_path: "~/.claude/skills/browser",
      harness: "claude_code" as const,
      conflict: null,
      duplicate: true,
      managed: true,
    },
    {
      id: "cand_docs",
      name: "docs",
      description: "Read and edit shared documents without losing comments.",
      version: "f1a7c30",
      source_path: "~/.config/opencode/skills/docs",
      harness: "opencode" as const,
      conflict: "a different version already uses this name",
      duplicate: false,
    },
  ];
  const candidates = found.map((candidate) => ({
    ...candidate,
    managed: candidate.managed === true || adopted.has(candidate.source_path),
  }));
  return {
    candidates,
    conflicts: candidates.filter((candidate) => candidate.conflict).length,
    duplicates: candidates.filter((candidate) => candidate.duplicate).length,
  };
}

function buildMcpImportPreview(existing: McpServerView[], harness: HarnessKind): McpImportPreview {
  const has = (name: string) => existing.some((server) => server.name === name);
  // Codex shares one server with Claude Code and adds one of its own; the
  // others have no config file, so detection shows every case at once.
  if (harness === "codex") {
    return {
      harness,
      origins: ["~/.codex/config.toml"],
      candidates: [
        {
          name: "figma",
          transport: {
            type: "stdio",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-figma"],
            cwd: null,
            env_keys: ["FIGMA_TOKEN"],
          },
          origin: "~/.codex/config.toml",
          existing: has("figma"),
        },
        {
          name: "linear",
          transport: { type: "http", url: "https://mcp.linear.app/mcp", header_keys: [] },
          origin: "~/.codex/config.toml",
          existing: has("linear"),
          notes: { off: true, reads: ["bearer_token_env_var"], missing: ["bearer_token_env_var"] },
        },
      ],
      conflicts: [],
      selective: true,
    };
  }
  if (harness !== "claude_code") {
    return { harness, origins: [], candidates: [], conflicts: [], selective: true };
  }
  const conflicting = existing.find((server) => server.name === "playwright");
  const transport: McpTransportView = {
    type: "stdio",
    command: "npx",
    args: ["-y", "@modelcontextprotocol/server-figma"],
    cwd: null,
    env_keys: ["FIGMA_TOKEN"],
  };
  const incoming: McpTransportView = {
    type: "http",
    url: "http://127.0.0.1:8944/mcp",
    header_keys: [],
  };
  return {
    harness: "claude_code",
    origins: ["~/.claude.json", "~/code/api/.mcp.json"],
    candidates: [
      {
        name: "figma",
        transport,
        origin: "~/.claude.json",
        existing: has("figma"),
        notes: { reads: ["FIGMA_TOKEN"] },
      },
      {
        name: "chrome-devtools",
        transport: incoming,
        origin: "~/code/api/.mcp.json",
        existing: has("chrome-devtools"),
      },
    ],
    conflicts: conflicting
      ? [
          {
            name: "playwright",
            existing: conflicting.transport,
            incoming,
            options: [
              { action: "keep_mine" },
              { action: "use_theirs" },
              { action: "rename", name: "playwright-local" },
              { action: "skip" },
            ],
          },
        ]
      : [],
    selective: true,
  };
}

/** A transport as an input that keeps every stored secret. */
function inputOf(view: McpTransportView): McpServerInput["transport"] {
  const keep = (names: string[]) => names.map((name) => ({ name, value: null }));
  return view.type === "stdio"
    ? {
        type: "stdio",
        command: view.command,
        args: view.args,
        cwd: view.cwd,
        env: keep(view.env_keys),
      }
    : { type: view.type, url: view.url, headers: keep(view.header_keys) };
}

function transportView(input: McpServerInput["transport"]): McpTransportView {
  if (input.type === "stdio") {
    return {
      type: "stdio",
      command: input.command,
      args: input.args,
      cwd: input.cwd,
      env_keys: input.env.map((entry) => entry.name),
    };
  }
  return {
    type: input.type,
    url: input.url,
    header_keys: input.headers.map((entry) => entry.name),
  };
}

function skillFromSource(
  source: SkillSource,
  name: string,
  harnesses: HarnessKind[],
): SkillSummary {
  const version = `${Math.random().toString(16).slice(2, 9)}`;
  const installs = MOCK_HARNESSES.map((harness) =>
    install(name, harness, harnesses.includes(harness) ? version : null, {
      missing: !harnesses.includes(harness),
    }),
  );
  return {
    id: `skl_${name.replace(/[^a-z0-9]+/gi, "_")}`,
    name,
    description: "Added from the mock daemon.",
    version,
    source,
    total_bytes: 8_400,
    updated_at: iso(),
    installs,
    conflicts: 0,
    skills_sh: null,
  };
}

function makeSubagent(
  overrides: Partial<SubagentView> &
    Pick<
      SubagentView,
      "subagent_id" | "parent_thread_id" | "task" | "harness" | "host" | "model" | "state"
    >,
): SubagentView {
  const terminal =
    overrides.state === "completed" ||
    overrides.state === "cancelled" ||
    overrides.state === "failed" ||
    overrides.state === "budget_exceeded";
  const agentState: AgentState =
    overrides.state === "completed"
      ? "done"
      : overrides.state === "running"
        ? "running_tool"
        : overrides.state === "awaiting_approval"
          ? "awaiting_approval"
          : overrides.state === "failed" || overrides.state === "budget_exceeded"
            ? "error"
            : "queued";
  return {
    child_thread_id: null,
    isolation: "shared",
    workspace_path: "/home/you/code/rein",
    branch: null,
    depth: 1,
    agent_state: agentState,
    progress: { turns_started: 0, turns_completed: 0, tokens: 0, elapsed_ms: 0, current: null },
    budget: { max_turns: 20, max_wall_time_secs: 900, max_tokens: 50_000 },
    context: { kind: "none" },
    credential: { label: "Claude subscription", shared_with_parent: true },
    created_at: iso(-90_000),
    started_at: null,
    finished_at: terminal ? iso(-10_000) : null,
    result: null,
    ...overrides,
  };
}

/** A realistic delegation tree for the mock inbox. */
function buildSubagents(scenario: string): Map<string, SubagentView> {
  const map = new Map<string, SubagentView>();
  if (scenario === "empty" || scenario === "nohosts" || scenario === DEMO_SCENARIO) return map;
  const seeds: SubagentView[] = [
    makeSubagent({
      subagent_id: "sa_bisect",
      parent_thread_id: "thr_a",
      child_thread_id: "thr_sa_bisect",
      task: "Bisect the auth fixture change on CI",
      harness: "codex",
      host: "atlas",
      model: "mock-codex-a",
      isolation: "worktree",
      branch: "rein/fix-flaky-auth-bisect",
      state: "awaiting_approval",
      depth: 1,
      created_at: iso(-7 * 60_000),
      started_at: iso(-7 * 60_000),
      progress: {
        turns_started: 5,
        turns_completed: 4,
        tokens: 12_800,
        elapsed_ms: 96_000,
        current: "Waiting to run `cargo test -p rein-daemon auth`",
      },
    }),
    makeSubagent({
      subagent_id: "sa_retry",
      parent_thread_id: "thr_a",
      child_thread_id: "thr_sa_retry",
      task: "Trace the flaky retry timer in the web suite",
      harness: "opencode",
      host: "atlas-wsl",
      model: "mock-claude-a",
      state: "running",
      depth: 1,
      created_at: iso(-4 * 60_000),
      started_at: iso(-4 * 60_000),
      progress: {
        turns_started: 3,
        turns_completed: 2,
        tokens: 6_100,
        elapsed_ms: 41_000,
        current: "Reading apps/web/src/retry.test.ts",
      },
    }),
    makeSubagent({
      subagent_id: "sa_retry_fixture",
      parent_thread_id: "thr_a",
      child_thread_id: "thr_sa_retry_fixture",
      task: "Shrink the retry fixture so the timer cannot drift",
      harness: "opencode",
      host: "atlas-wsl",
      model: "mock-claude-a",
      state: "starting",
      depth: 2,
      created_at: iso(-40_000),
      progress: {
        turns_started: 0,
        turns_completed: 0,
        tokens: 0,
        elapsed_ms: 8_000,
        current: "Preparing workspace",
      },
    }),
    makeSubagent({
      subagent_id: "sa_audit",
      parent_thread_id: "thr_a",
      child_thread_id: "thr_sa_audit",
      task: "Audit the session store for double writes",
      harness: "claude_code",
      host: "atlas",
      model: "mock-claude-a",
      state: "completed",
      depth: 1,
      created_at: iso(-19 * 60_000),
      started_at: iso(-19 * 60_000),
      finished_at: iso(-11 * 60_000),
      progress: {
        turns_started: 8,
        turns_completed: 8,
        tokens: 31_400,
        elapsed_ms: 214_000,
        current: null,
      },
      result: {
        text: "The store writes the same session twice when a refresh lands mid-flight. One guarded write fixes it; tests added.",
        usage: {
          input_tokens: 22_400,
          output_tokens: 9_000,
          cached_input_tokens: 6_000,
          cost_micros: 0,
          duration_ms: 214_000,
          generation_ms: 180_000,
          tps: 50,
        },
        files_changed: [
          { path: "src/auth/session.ts", status: "M" },
          { path: "src/auth/session.test.ts", status: "A" },
        ],
        error: null,
      },
    }),
  ];
  for (const view of seeds) map.set(view.subagent_id, view);
  return map;
}

/** Placeholder models the demo proxy serves; rein names no real model. */
const MOCK_PROXY_MODELS: ProxyModel[] = [
  {
    id: "mock-claude-a",
    display_name: "Mock Claude A",
    shape: "claude",
    source: "claude",
    alias_of: null,
    owned_by: "anthropic",
    context_length: 200_000n,
    max_output_tokens: 64_000n,
    fork_enriched: true,
  },
  {
    id: "mock-claude-b",
    display_name: "Mock Claude B",
    shape: "claude",
    source: "claude",
    alias_of: null,
    owned_by: "anthropic",
    context_length: 200_000n,
    max_output_tokens: 32_000n,
    fork_enriched: true,
  },
  {
    id: "mock-codex-a",
    display_name: "Mock Codex A",
    shape: "open_ai",
    source: "open_ai",
    alias_of: null,
    owned_by: "openai",
    context_length: 272_000n,
    max_output_tokens: 128_000n,
    fork_enriched: true,
  },
  {
    id: "fast",
    display_name: "Fast",
    shape: "open_ai",
    source: "alias",
    alias_of: "mock-claude-c",
    owned_by: null,
    context_length: 200_000n,
    max_output_tokens: 16_000n,
    fork_enriched: false,
  },
  {
    id: "mock-gemini-a",
    display_name: "Mock Gemini A",
    shape: "gemini",
    source: "gemini",
    alias_of: null,
    owned_by: "google",
    context_length: 1_000_000n,
    max_output_tokens: 65_536n,
    fork_enriched: false,
  },
];

/**
 * One access key's catalogue. The demo's second and later keys stand for a
 * key the proxy limits to some models, so they list fewer.
 */
function mockProxyCatalog(profileId: string, accessKey: string | null = null): ProxyModelCatalog {
  const restricted = accessKey !== null && accessKey !== "k0";
  return {
    profile_id: profileId,
    access_key: accessKey,
    models: restricted
      ? MOCK_PROXY_MODELS.filter((_, index) => index % 2 === 1)
      : MOCK_PROXY_MODELS,
    aliases_merged: !restricted,
    fetched_at: iso(),
  };
}

/** Where the demo keeps one key's catalogue. */
function mockCatalogKey(profileId: string, accessKey: string | null): string {
  return accessKey ? `${profileId}#${accessKey}` : profileId;
}

const MOCK_HARNESS_PATHS: Record<HarnessKind, string> = {
  claude_code: "~/.claude/settings.json",
  codex: "~/.codex/auth.json · ~/.codex/config.toml",
  opencode: "~/.local/share/opencode/auth.json · ~/.config/opencode/opencode.json",
  antigravity: "~/.gemini/antigravity-cli/settings.json",
  acp: "the agent's own configuration",
};

/** The redacted settings the daemon would report for one harness. */
function mockHarnessRow(
  harness: HarnessKind,
  enabled: boolean,
  verified: boolean,
  note: string | null,
  baseUrl = "http://127.0.0.1:8317",
  accessKey: string | null = null,
): ProxyHarnessOverride {
  // The thread's model is only known when a session starts, so the preview
  // leaves out every model-bearing line, as the daemon does.
  const preview: ProxyEnvLine[] =
    harness === "claude_code"
      ? [
          { name: "ANTHROPIC_BASE_URL", value: baseUrl },
          { name: "ANTHROPIC_AUTH_TOKEN", value: null },
        ]
      : harness === "codex"
        ? [
            { name: "REIN_CODEX_BASE_URL", value: `${baseUrl}/v1` },
            { name: "CLIPROXY_API_KEY", value: null },
          ]
        : harness === "opencode"
          ? [
              { name: "REIN_OPENCODE_BASE_URL", value: `${baseUrl}/v1` },
              { name: "REIN_OPENCODE_API_KEY", value: null },
            ]
          : [
              { name: "GOOGLE_GEMINI_BASE_URL", value: baseUrl },
              { name: "GEMINI_API_KEY", value: null },
            ];
  return {
    harness,
    enabled,
    access_key: accessKey,
    verified,
    note,
    config_path: MOCK_HARNESS_PATHS[harness],
    preview,
  };
}

function mockProxyProfile(): ProxyProfile {
  return {
    id: "prx_mock",
    name: "CLIProxyAPI on atlas",
    base_url: "http://127.0.0.1:8317",
    default: true,
    has_management_key: true,
    has_api_key: true,
    access_keys: [
      { id: "k0", label: "main", has_secret: true },
      { id: "k1", label: "cheap", has_secret: true },
    ],
    harnesses: [
      mockHarnessRow("claude_code", true, true, null),
      mockHarnessRow("codex", false, true, null, "http://127.0.0.1:8317", "k1"),
      mockHarnessRow("opencode", false, true, null),
      mockHarnessRow("antigravity", false, false, "Unverified in this repository"),
    ],
    capabilities: {
      reachable: true,
      management: "available",
      version: "v8.0.69",
      commit: "a1b2c3d",
      build_date: "2026-10-30T09:00:00Z",
      plugin_support: true,
      usage_queue: true,
      legacy_usage: false,
      v8_config: true,
      v8_etag: 'W/"mock"',
      performance: true,
      api_key_usage: true,
      credentials_verify: false,
      cooldowns: true,
      quota_providers: true,
      openai_models: true,
      claude_models: true,
      gemini_models: true,
      fork_model_enrichment: true,
      detected_at: iso(-12 * 60_000),
    },
  };
}

function mockProxyReport(): ProxyTestReport {
  return {
    capabilities: mockProxyProfile().capabilities ?? {
      reachable: true,
      management: "available",
      version: null,
      commit: null,
      build_date: null,
      plugin_support: false,
      usage_queue: false,
      legacy_usage: false,
      v8_config: false,
      v8_etag: null,
      performance: false,
      api_key_usage: false,
      credentials_verify: false,
      cooldowns: false,
      quota_providers: false,
      openai_models: false,
      claude_models: false,
      gemini_models: false,
      fork_model_enrichment: false,
      detected_at: iso(),
    },
    latency_ms: 23n,
    diagnostics: [
      {
        level: "info",
        code: "fork_detected",
        message: "This is a CLIProxyAPI fork with the performance and usage-queue routes.",
        hint: "No action needed.",
      },
      {
        level: "info",
        code: "legacy_usage_missing",
        message: "The ≤ 6.9 usage endpoint is absent, so rein counts usage itself.",
        hint: "That is expected on 6.10 and newer.",
      },
    ],
  };
}

function totalOf(usage: Usage): UsageTotals {
  const input = Math.round(usage.input_tokens * 0.82);
  return {
    input_tokens: usage.input_tokens,
    output_tokens: usage.output_tokens,
    cached_input_tokens: Math.round(input * 0.35),
    cached_creation_tokens: Math.round(input * 0.05),
    cost_micros: usage.cost_micros,
    ttft_ms: 640,
    tps: usage.duration_ms > 0 ? (usage.output_tokens / (usage.duration_ms / 1000)) * 0.8 : 0,
    wall_ms: usage.duration_ms,
    generation_ms: Math.round(usage.duration_ms * 0.72),
    active_ms: usage.duration_ms,
    idle_ms: Math.round(usage.duration_ms * 0.35),
    runtime_ms: Math.round(usage.duration_ms * 1.35),
    turns: 1,
  };
}

function addTotals(left: UsageTotals, right: UsageTotals): UsageTotals {
  return {
    input_tokens: left.input_tokens + right.input_tokens,
    output_tokens: left.output_tokens + right.output_tokens,
    cached_input_tokens: left.cached_input_tokens + right.cached_input_tokens,
    cached_creation_tokens: left.cached_creation_tokens + right.cached_creation_tokens,
    cost_micros: left.cost_micros + right.cost_micros,
    ttft_ms: left.ttft_ms + right.ttft_ms,
    tps: left.tps + right.tps,
    wall_ms: left.wall_ms + right.wall_ms,
    generation_ms: left.generation_ms + right.generation_ms,
    active_ms: left.active_ms + right.active_ms,
    idle_ms: left.idle_ms + right.idle_ms,
    runtime_ms: left.runtime_ms + right.runtime_ms,
    turns: left.turns + right.turns,
  };
}

function emptyTotals(): UsageTotals {
  return {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cached_creation_tokens: 0,
    cost_micros: 0,
    ttft_ms: 0,
    tps: 0,
    wall_ms: 0,
    generation_ms: 0,
    active_ms: 0,
    idle_ms: 0,
    runtime_ms: 0,
    turns: 0,
  };
}

function meanTotals(totals: UsageTotals, turns: number): UsageTotals {
  if (turns <= 0) return totals;
  return {
    ...totals,
    ttft_ms: totals.ttft_ms / turns,
    tps: totals.tps / turns,
  };
}

function scaleTotals(totals: UsageTotals, ratio: number): UsageTotals {
  const scale = (value: number) => Math.round(value * ratio);
  return {
    input_tokens: scale(totals.input_tokens),
    output_tokens: scale(totals.output_tokens),
    cached_input_tokens: scale(totals.cached_input_tokens),
    cached_creation_tokens: scale(totals.cached_creation_tokens),
    cost_micros: scale(totals.cost_micros),
    ttft_ms: totals.ttft_ms,
    tps: totals.tps,
    wall_ms: scale(totals.wall_ms),
    generation_ms: scale(totals.generation_ms),
    active_ms: scale(totals.active_ms),
    idle_ms: scale(totals.idle_ms),
    runtime_ms: scale(totals.runtime_ms),
    turns: totals.turns * ratio,
  };
}

/**
 * Placeholder native model lists, as each harness CLI would report them: the
 * model the harness runs by default marked (with its default level, where the
 * CLI names one), and no "Default" placeholder entry.
 */
const MOCK_HARNESS_MODELS: Record<Exclude<HarnessKind, "acp">, HarnessModel[]> = {
  claude_code: [
    mockModel("mock-claude-a", "Mock Claude A", true, ["low", "medium", "high", "max"]),
    mockModel("mock-claude-b", "Mock Claude B", false, ["low", "medium", "high", "max"]),
  ],
  codex: [
    mockModel("mock-codex-a", "Mock Codex A", true, ["low", "medium", "high"], "medium"),
    mockModel("mock-codex-b", "Mock Codex B", false, ["low", "medium"], "low"),
  ],
  opencode: [
    mockModel("mock/model-a", null, false, []),
    mockModel("mock/model-b", null, false, []),
  ],
  antigravity: [mockModel("mock-gemini-a", "Mock Gemini A", true, [])],
};

function mockModel(
  id: string,
  displayName: string | null,
  isDefault: boolean,
  efforts: string[],
  defaultEffort?: string,
): HarnessModel {
  return {
    id,
    display_name: displayName,
    description: null,
    is_default: isDefault,
    efforts,
    ...(defaultEffort ? { default_effort: defaultEffort } : {}),
  };
}

/**
 * The name each mock computer was given (ADR-141), kept for the page's life
 * so a reconnect, or another connection to the same computer, says it too.
 */
const mockComputerNames = new Map<string, string | null>();

/** An in-browser daemon used by `?mock=1` for development and screenshots. */
class MockDaemon {
  private readonly threads: Map<string, MockThread>;
  private readonly hosts: HostSummary[];
  private seq = 0;
  private disposed = false;
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();
  private readonly approvals = new Map<string, MockApproval>();
  private readonly blobs = new Map<string, MockBlob>();
  private readonly uploads = new Map<string, MockUpload>();
  private readonly uploadsByStream = new Map<number, string>();
  private nextStream = 7_000;
  private readonly startedStreams = new Set<string>();
  private readonly terminals = new Map<string, MockTerminal>();
  private readonly subagents: Map<string, SubagentView>;
  private readonly fs = createMockFs();
  private mcpServers: McpServerView[];
  private readonly mcpTools = { ...MOCK_MCP_TOOLS };
  private skillInventory: SkillInventory;
  /** Settings → Labs → Rewind files with Edit from here, off by default. */
  private rewindFilesEnabled = false;
  private gitForkPrs = false;
  /** Demo mode's Labs → Agent browser access (ADR-148). */
  private browserAgentAccess = false;
  private browserAgentScripts = false;
  /** Rein's tools per harness, and what else agents may do (both off by default). */
  private agentTools: AgentToolSettings = {
    enabled: { by_harness: [], by_machine: [] },
    forge_actions: false,
    thread_coordination: false,
    project_management: false,
    environment_management: false,
    thread_moves: false,
    app_appearance: false,
    home_widgets: false,
    issue_actions: false,
    workflow_actions: false,
    council: { enabled: false, threshold: 9, reviewers: [] },
  };
  private appearance: MachineAppearance = { color: null };
  private accountLimitsInterval: AccountLimitsInterval = "five_minutes";
  private usagePriceOverrides: Record<string, ModelPriceOverride> = {};
  private usageHiddenModels = new Set<string>();
  /** Each hidden model's mark: the hide that last named it (as the daemon keeps it). */
  private usageHiddenMarks = new Map<string, string>();
  private usageHideCount = 0;
  /** Merged usage models: each member id to its row's name, as the daemon keeps them. */
  private usageModelMerges = new Map<string, string>();
  /** Bumped on every re-arm, so only the latest background read pushes. */
  private accountLimitsPush = 0;
  private accountLimitsPushArmed = false;
  private lifecycleSettings: ThreadLifecycleSettings = {
    auto_settle_after_days: 7,
    settle_on_merge: true,
    keep_pull_requests: false,
    suggest_next_prompt: true,
    keep_awake: true,
    max_active_subagents: 0,
    snooze_presets: [
      { kind: "after", minutes: 60 },
      { kind: "after", minutes: 180 },
      { kind: "at", day: "today", time: "18:00" },
      { kind: "at", day: "tomorrow", time: "09:00" },
      { kind: "at", day: "monday", time: "09:00" },
    ],
  };
  private guestLinksEnabled = false;
  /** The demo has no text generators, so host dictation starts and stays off. */
  private dictationSettings: DictationSettings = {
    generator_id: null,
    model: null,
    language: null,
  };
  private textGenerationSettings: TextGenerationSettings = {
    title: { mode: "off", harness: null, generator_id: null, model: null },
    source_control: {
      mode: "off",
      harness: null,
      generator_id: null,
      model: null,
      instructions: null,
    },
  };
  private skillConflicts: SkillConflict[];
  private skillPreview: SkillImportPreview | null = null;
  /** Registered projects and the fake folder tree the add-project browser walks. */
  private projects: Project[] = [
    {
      id: "prj_infra",
      host: "atlas",
      path: "/home/you/code/infra",
      name: "infra",
      created_at: new Date(Date.now() - 86_400_000).toISOString(),
      git: true,
      repo: "github.com/you/infra",
    },
  ];
  /** Background clones, with the timers that move them along. */
  private clones = new Map<string, ProjectClone>();
  /** The managed clone folder; null is `~/rein`. */
  private managedRoot: string | null = null;
  private folders = new Map<string, { git: boolean }>([
    ["/home/you", { git: false }],
    ["/home/you/code", { git: false }],
    ["/home/you/code/api", { git: true }],
    ["/home/you/code/rein", { git: true }],
    ["/home/you/code/rein-connect", { git: true }],
    ["/home/you/code/web", { git: true }],
    ["/home/you/code/desktop", { git: true }],
    ["/home/you/code/infra", { git: true }],
    ["/home/you/code/scratch", { git: false }],
    ["/home/you/Documents", { git: false }],
    ["/home/you/Downloads", { git: false }],
  ]);
  /** Harness folders that carry the rein marker after an import with `manage`. */
  private adoptedSkillPaths = new Set<string>();
  private syncEmitted = false;
  private readonly forge = new MockForge();
  private readonly memory = new MockMemory();
  /** The demo's workflows load on the first workflow request (ADR-152). */
  private workflows: Promise<MockWorkflows> | null = null;
  private readonly projectConfig = new MockProjectConfig();
  private readonly projectFolders = new MockProjectFolders();
  private readonly voiceWords = new MockVoiceWords();
  private created = 0;
  private nextTerminal = 0;
  private readonly failLists: boolean;
  private readonly failThread: boolean;
  /** The `load` scenario's machine is short of memory and disk (ADR-140). */
  private hostLoad: HostLoad | null = null;
  /** `origin-offline` in `?scenario=`: a worktree started from origin cannot reach the remote. */
  private readonly originOffline: boolean;
  /** Keep the skeleton screens up while still publishing cached hosts. */
  private readonly holdLists: boolean;
  private resumePolicy: AutoResumePolicy = {
    failover: true,
    max_wait_ms: 6 * 60 * 60_000,
    prompt: "The provider limit has reset. Continue the turn from where it stopped.",
    jitter_ms: 15_000,
  };
  private schedules: ResumeSchedule[] = [];
  private limitHistory: LimitStatus[] = [];
  private proxyProfiles: ProxyProfile[] = [];
  private harnessVersions: HarnessVersionInfo[] = mockHarnessVersions();
  /** Outside agents (Labs) and phone alerts, off as on a new computer. */
  private outsideAgents = false;
  private agentAlerts = false;
  private acpAgents: AcpAgent[] = [];
  /** Full configurations; only the admin get request returns these. */
  private acpSpecs = new Map<string, AcpAgentSpec>();
  private harnessUpdating = new Set<HarnessKind>();
  private worktrees: TrackedWorktree[] = mockWorktrees();
  private worktreeSettings: WorktreeSettings = {
    location: null,
    branch_prefix: "rein/",
    naming: { style: "fixed" },
    cleanup: { after_days: null },
  };
  private proxyCatalogs = new Map<string, ProxyModelCatalog>();
  private networkAccess = { enabled: false };
  /** Devices paired directly; seeded so Settings shows a realistic list. */
  private directDevices: DirectDevice[] = [
    {
      key: "3f9a1c0e".padEnd(64, "0"),
      scopes: ["view", "approve"],
      paired_at: new Date(Date.now() - 3 * 86_400_000).toISOString(),
      connected: false,
    },
  ];

  /** Demo mode's simulators, emulators and Android phones (ADR-153). */
  private readonly deviceHub: MockDevices;
  /** The phone widgets this computer's demo threads keep (ADR-276). */
  private readonly homeWidgets: MockHomeWidgets;

  constructor(
    private readonly handlers: TransportHandlers,
    scenario: string,
    private readonly attempt = 0,
    private readonly computer?: MockComputer,
  ) {
    this.deviceHub = new MockDevices(scenario);
    this.hosts = buildHosts(scenario);
    this.threads = buildThreads(scenario);
    if (scenario === GROUPS_SCENARIO) {
      this.lifecycleSettings = { ...this.lifecycleSettings, thread_groups: true };
    }
    if (computer) {
      // One computer of the dev account: its own host and the WSL hosts
      // named after it, and only their threads.
      const own = (hostId: string) =>
        hostId === computer.host || hostId.startsWith(`${computer.host}-`);
      this.hosts = this.hosts.filter((host) => own(host.host_id));
      for (const [id, entry] of this.threads) {
        if (!own(entry.summary.host)) this.threads.delete(id);
      }
      // Each computer registers its own projects; the same repository can be
      // on both, at different paths (ADR-134).
      this.projects = mockComputerProjects(computer.host);
      // orion keeps different thread and auto-resume settings, so Settings
      // under All computers shows them as Mixed (ADR-159).
      if (computer.host === "orion") {
        this.lifecycleSettings = {
          ...this.lifecycleSettings,
          auto_settle_after_days: 14,
          keep_pull_requests: true,
        };
        this.resumePolicy = { ...this.resumePolicy, failover: false };
        // Its own worktree folder (a path there) and branch prefix, and its
        // own submodule default, so Worktrees and Projects show Mixed too.
        this.worktreeSettings = {
          location: "/srv/worktrees",
          branch_prefix: "orion/",
          naming: { style: "semantic" },
          cleanup: { after_days: 14 },
        };
        this.projectConfig.setDefaults({ submodules: "top_level" });
      }
    }
    this.homeWidgets = new MockHomeWidgets((threadId) => this.threads.has(threadId));
    // Demo colours for the dev account's computers (ADR-150), so the sidebar
    // shows their marks; the plain mock daemon is atlas.
    this.appearance = { color: MOCK_COMPUTER_COLORS[computer?.host ?? "atlas"] ?? null };
    this.mcpServers = buildMcpServers();
    this.skillInventory = buildSkillInventory();
    this.skillConflicts = buildSkillConflicts();
    this.subagents = buildSubagents(scenario);
    if (scenario === DEMO_SCENARIO) {
      this.projects = [DEMO_PROJECT];
      this.folders.set(DEMO_PROJECT.path, { git: true });
    }
    // The error scenario renders the cached inbox, then fails the reload so
    // the partial-host banner and the thread error state are both visible.
    this.failLists = scenario === "error" && this.attempt > 0;
    this.failThread = scenario === "error";
    // Scenarios combine with commas: `?scenario=origin-offline,long-project`.
    const tokens = scenario.split(",");
    this.originOffline = tokens.includes("origin-offline");
    if (tokens.includes("long-project")) {
      // A registered git project whose name runs past a phone's width.
      this.projects.push({
        id: "prj_long",
        host: "atlas",
        path: "/home/you/code/payments-reconciliation-service-for-europe",
        name: "payments-reconciliation-service-for-europe",
        created_at: new Date(Date.now() - 3_600_000).toISOString(),
        git: true,
      });
    }
    this.holdLists = scenario === "loading";
    if (scenario === "load") this.hostLoad = mockHostLoad();
    // A large registry without the default demo's pending sync decisions.
    if (scenario === "mcp-many") {
      this.mcpSyncAsks = [];
      this.mcpSyncConflicts = [];
      const names = [
        "airtable",
        "asana",
        "aws-docs",
        "buildkite",
        "calendar",
        "cloudflare",
        "confluence",
        "context7",
        "datadog",
        "docker",
        "figma",
        "filesystem",
        "gitlab",
        "grafana",
        "jira",
        "kubernetes",
        "maps",
        "neon",
        "npm",
        "obsidian",
        "redis",
        "slack",
        "sqlite",
        "stripe",
        "supabase",
        "vercel",
      ];
      for (const [index, name] of names.entries()) {
        const stopped = index % 4 === 2;
        const tools = [
          tool(name, "search", "Search records by keyword.", true),
          tool(name, "get", "Read a record by ID.", true),
          tool(name, "list", "List recent records.", true),
          tool(name, "get_status", "Check the service status.", true),
          tool(name, "create", "Create a record.", false),
          tool(name, "update", "Change an existing record.", false),
        ].slice(0, 2 + (index % 5));
        this.mcpTools[name] = tools;
        this.mcpServers.push(
          mcpServer({
            name,
            transport:
              index % 3 === 1
                ? { type: "stdio", command: "uvx", args: [`mcp-${name}`], cwd: null, env_keys: [] }
                : {
                    type: "http",
                    url: `https://mcp.${name}.test/mcp`,
                    header_keys: ["Authorization"],
                  },
            tags: [],
            enabled: {
              by_harness: index % 3 === 0 ? [{ harness: "opencode", enabled: false }] : [],
              by_machine: stopped ? [{ machine: "atlas", enabled: false }] : [],
            },
            status: stopped ? "stopped" : "ready",
            tool_count: stopped ? 0 : tools.length,
            last_error: null,
            runs_on: null,
            shared_to: [],
            imported_from: null,
          }),
        );
      }
    }
    // A computer just signed in that nobody confirmed for MCP secrets yet
    // (ADR-136): its synced servers wait and it asks about nobody.
    if (scenario === "mcp-new-computer") {
      this.mcpNewComputer = true;
      this.mcpSyncAsks = [];
      this.mcpSyncConflicts = [];
    }
    // orion confirmed this new computer; the person has not accepted orion
    // here yet, so its synced server still waits (ADR-136, both sides).
    if (scenario === "mcp-sign-in") {
      const linear = this.mcpServers.find((server) => server.name === "linear");
      if (linear) {
        linear.status = "error";
        linear.tool_count = 0;
        linear.last_error = "it needs you to sign in";
        linear.sign_in = "needed";
      }
    }
    if (scenario === "mcp-accept-computer") {
      this.mcpSyncAsks = [
        {
          device_id: "dev_mock_orion",
          name: "orion",
          fingerprint: "A41D 0E77 5C2B 93F0 18D6",
          ask: "accept",
          key_changed: false,
        },
      ];
      this.mcpSyncConflicts = [];
    }
    this.blobs.set(DEMO_IMAGE_ID, {
      bytes: DEMO_IMAGE_BYTES,
      name: DEMO_IMAGE_NAME,
      mime: DEMO_IMAGE_MIME,
      size: DEMO_IMAGE_BYTES.length,
      created_at: iso(-12 * 60_000),
    });
    this.blobs.set(DEMO_LOG_ID, {
      bytes: DEMO_LOG_BYTES,
      name: DEMO_LOG_NAME,
      mime: "text/plain",
      size: DEMO_LOG_BYTES.length,
      created_at: iso(-12 * 60_000),
    });
    for (const entry of this.threads.values()) {
      entry.wire = entry.events.map((event) => {
        this.seq += 1;
        return { seq: this.seq, event };
      });
    }
    const limited = [...this.threads.values()].find(
      (entry) => entry.summary.limit?.reset_at,
    )?.summary;
    if (limited) {
      this.limitHistory = [
        {
          thread_id: limited.thread_id,
          harness: limited.harness,
          account: "orion",
          provider: "openai",
          model: limited.model,
          reset_at: limited.limit?.reset_at ?? null,
          message: limited.limit?.message ?? "Weekly limit reached.",
          consumed: 100,
          limit: 100,
          observed_at: iso(-60 * 60_000),
          source: "harness",
        },
        {
          thread_id: null,
          harness: "claude_code",
          account: "atlas",
          provider: "anthropic",
          model: "mock-claude-a",
          reset_at: iso(3 * 24 * 60 * 60_000),
          message: "Weekly budget is 78% consumed.",
          consumed: 78,
          limit: 100,
          observed_at: iso(-3 * 60 * 60_000),
          source: "proxy",
        },
        {
          thread_id: null,
          harness: "antigravity",
          account: "orion",
          provider: "google",
          model: "mock-gemini-a",
          reset_at: iso(11 * 60 * 60_000),
          message: "Daily budget is 23% consumed.",
          consumed: 23,
          limit: 100,
          observed_at: iso(-5 * 60 * 60_000),
          source: "provider",
        },
      ];
      if (limited.resume_at) {
        this.schedules = [
          {
            schedule_id: "sched_mock1",
            thread_id: limited.thread_id,
            scheduled_at: iso(-30 * 60_000),
            resume_at: limited.resume_at,
            attempt: 0,
            state: "scheduled",
            reason: "The provider reset time is known.",
            prompt: this.resumePolicy.prompt,
            mode_ceiling: null,
            failover: {
              model: "mock-claude-a",
              account: "anthropic-work.json",
              account_label: "anthropic-work",
              reason: "Same family, warmer credential",
            },
            last_error: null,
          },
        ];
      }
    }
    this.proxyProfiles = [mockProxyProfile()];
    this.proxyCatalogs.set(mockCatalogKey("prx_mock", "k0"), mockProxyCatalog("prx_mock", "k0"));
  }

  dispose(): void {
    this.disposed = true;
    this.deviceHub.dispose();
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
  }

  receive(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") {
      const frame = decodeBinaryFrame(data);
      if (frame?.kind === TerminalBinaryKind.PtyInput) {
        const payload = new TextDecoder().decode(frame.payload);
        this.later(8, () => {
          if (!this.disposed) this.handleInput(frame.streamId, payload);
        });
        return;
      }
      this.handleBinary(data);
      return;
    }

    let frame: ClientFrame;
    try {
      frame = JSON.parse(data) as ClientFrame;
    } catch {
      return;
    }

    this.later(90 + Math.random() * 160, () => {
      if (this.disposed) return;
      this.handle(frame);
    });
  }

  /** Echoes keystrokes and answers the handful of commands the mock knows. */
  private handleInput(streamId: number, input: string): void {
    const terminal = [...this.terminals.values()].find(
      (entry) => entry.info.stream_id === streamId,
    );
    if (!terminal) return;
    for (const char of input) {
      if (char === "\r" || char === "\n") {
        this.emitOutput(terminal, "\r\n");
        this.emitOutput(terminal, `${this.runCommand(terminal, terminal.line)}\r\n`);
        terminal.line = "";
        this.emitOutput(terminal, this.prompt(terminal));
      } else if (char === "\u0003") {
        terminal.line = "";
        this.emitOutput(terminal, "^C\r\n");
        this.emitOutput(terminal, this.prompt(terminal));
      } else if (char === "\u007f") {
        if (terminal.line.length > 0) {
          terminal.line = terminal.line.slice(0, -1);
          this.emitOutput(terminal, "\b \b");
        }
      } else if (char === "\t") {
        terminal.line += "  ";
        this.emitOutput(terminal, "  ");
      } else if (char === "\u001b") {
        // Ignore escape sequences (arrow keys) in the mock.
      } else {
        terminal.line += char;
        this.emitOutput(terminal, char);
      }
    }
  }

  private prompt(terminal: MockTerminal): string {
    const cwd = terminal.info.cwd.replace(/^\/home\/[^/]+/, "~");
    return (
      `\u001b[38;5;110m${cwd}\u001b[0m \u001b[38;5;75mrein/fix-flaky-auth\u001b[0m\r\n` +
      `\u001b[38;5;114m$\u001b[0m `
    );
  }

  private runCommand(terminal: MockTerminal, line: string): string {
    const command = line.trim();
    if (!command) return "";
    if (command === "clear") {
      terminal.scrollback = "";
      return "\u001b[2J\u001b[H";
    }
    if (command === "pwd") return terminal.info.cwd;
    if (command === "ls" || command === "ls -a") {
      return "AGENTS.md  README.md  apps  crates  docs  package.json  scripts";
    }
    if (command.startsWith("echo ")) return command.slice(5);
    if (command === "git status" || command === "git status -sb") {
      return "On branch dev\nnothing to commit, working tree clean";
    }
    if (command === "git status --short") {
      return " M src/auth/session.test.ts\r\n M tests/setup.ts";
    }
    if (command.includes("vitest")) {
      return [
        "",
        " \u001b[2mRUN  v3.2.4 /home/dev/code/api\u001b[0m",
        "",
        " \u001b[32mok\u001b[0m src/auth/token.test.ts \u001b[2m(12 tests) 84ms\u001b[0m",
        " \u001b[32mok\u001b[0m src/auth/refresh.test.ts \u001b[2m(6 tests) 96ms\u001b[0m",
        " \u001b[32mok\u001b[0m src/auth/session.test.ts \u001b[2m(9 tests) 212ms\u001b[0m   \u001b[2mrun 1 of 3\u001b[0m",
        " \u001b[32mok\u001b[0m src/auth/session.test.ts \u001b[2m(9 tests) 207ms\u001b[0m   \u001b[2mrun 2 of 3\u001b[0m",
        " \u001b[32mok\u001b[0m src/auth/session.test.ts \u001b[2m(9 tests) 219ms\u001b[0m   \u001b[2mrun 3 of 3\u001b[0m",
        "",
        " \u001b[2mTest Files\u001b[0m  \u001b[32m5 passed\u001b[0m (5)",
        "      \u001b[2mTests\u001b[0m  \u001b[32m45 passed\u001b[0m (45)",
        "   \u001b[2mDuration\u001b[0m  2.84s",
      ].join("\r\n");
    }
    if (command === "help") {
      return "mock commands: ls, pwd, echo, git status, clear, help";
    }
    return `sh: command not found: ${command.split(" ")[0]}`;
  }

  private emitOutput(terminal: MockTerminal, text: string): void {
    if (this.disposed) return;
    terminal.seq += 1;
    terminal.scrollback += text;
    if (terminal.scrollback.length > 120_000) {
      terminal.scrollback = terminal.scrollback.slice(-80_000);
    }
    const bytes = encodeBinaryFrame({
      kind: TerminalBinaryKind.PtyOutput,
      streamId: terminal.info.stream_id,
      seq: terminal.seq,
      payload: new TextEncoder().encode(text),
    });
    this.handlers.onBinary?.(bytes.buffer as ArrayBuffer);
  }

  /** The highest durable sequence any thread's mock journal has emitted. */
  private wireHead(): number {
    let head = 0;
    for (const entry of this.threads.values()) {
      for (const record of entry.wire) head = Math.max(head, record.seq);
    }
    return head;
  }

  /** Demo mode's preview tunnel switch (ADR-158). */
  private previewTunnelEnabled = true;
  /** Demo servers stopped from the Servers list, by thread. */
  private stoppedDemoServers = new Map<string, Set<number>>();

  /** A thread's demo servers, without the ones stopped. */
  private demoServers(threadId: string): LocalServer[] {
    // Only the demo's web work runs dev servers; the other threads show
    // the empty list, as most threads would.
    if (!DEMO_SERVER_THREADS.has(threadId)) return [];
    const stopped = this.stoppedDemoServers.get(threadId);
    const servers: LocalServer[] = [
      {
        port: 5173,
        all_interfaces: false,
        process_name: "node",
        pid: 48213,
        source: { kind: "agent" },
      },
      {
        port: 8787,
        all_interfaces: true,
        process_name: "python3",
        pid: 48377,
        source: { kind: "terminal", terminal_id: "term_demo" },
      },
    ];
    return servers.filter((server) => !stopped?.has(server.port));
  }

  private demoServersView(threadId: string): LocalServersView {
    return {
      thread_id: threadId,
      servers: this.demoServers(threadId),
      discovery: "on",
      tunnel: this.previewTunnelEnabled ? "available" : "turned_off",
      stoppable: true,
    };
  }

  /**
   * A thread's dev servers in demo mode (ADR-158): a Vite app the agent
   * started and an API run from a terminal. Demo pages are drawn by the app
   * itself; nothing is tunnelled.
   */
  private handleLocalServers(id: number, request: LocalServersRequest): void {
    switch (request.type) {
      case "watch": {
        if (!request.thread_id) {
          this.ok(id, { type: "ack" });
          return;
        }
        this.ok(id, { type: "local_servers", view: this.demoServersView(request.thread_id) });
        return;
      }
      case "stop": {
        const stopped = this.stoppedDemoServers.get(request.thread_id) ?? new Set<number>();
        stopped.add(request.port);
        this.stoppedDemoServers.set(request.thread_id, stopped);
        this.ok(id, { type: "ack" });
        const view = this.demoServersView(request.thread_id);
        this.handlers.onMessage(wire({ kind: "local_servers_changed", view }));
        return;
      }
      case "open_tunnel":
        this.err(id, "unsupported", "The demo has no dev servers to reach.", "");
        return;
      case "unwatch":
      case "close_tunnel":
        this.ok(id, { type: "ack" });
        return;
      case "get_settings":
        this.ok(id, {
          type: "preview_tunnel_settings",
          settings: { enabled: this.previewTunnelEnabled },
          editable: true,
        });
        return;
      case "set_tunnel_enabled":
        this.previewTunnelEnabled = request.enabled;
        this.ok(id, {
          type: "preview_tunnel_settings",
          settings: { enabled: this.previewTunnelEnabled },
          editable: true,
        });
        return;
    }
  }

  private handle(frame: ClientFrame): void {
    const { body } = frame;
    // The demo never drops a connection, so a `once` copy is the first and
    // only one: it runs as the action it carries (ADR-210).
    if (body.type === "once") {
      this.handle({ id: frame.id, body: body.request });
      return;
    }
    if (
      this.holdLists &&
      body.type !== "hello" &&
      body.type !== "list_hosts" &&
      body.type !== "ping" &&
      body.type !== "subscribe"
    ) {
      return;
    }
    if (body.type.startsWith("skills_")) {
      this.handleSkills(frame.id, body as SkillsBody);
      return;
    }
    switch (body.type) {
      case "hello":
        this.ok(frame.id, {
          type: "hello",
          protocol_version: 1,
          server_version: "2.10.0-mock",
          device_id: "mock-device",
          // The plain mock daemon is the mock account's atlas: naming it
          // keeps atlas from being listed twice, as the machine in front and
          // again as another machine on the account (ADR-138).
          daemon_machine_id: this.computer?.machineId ?? MOCK_ATLAS_MACHINE_ID,
          local_host: this.computer?.host ?? "atlas",
          hosts: this.hosts,
          computer_name: this.computerName(),
          daemon_timezone: "Europe/Berlin",
          thread_lifecycle: 6,
          account_limits: true,
          usage_prices: true,
          usage_hidden_models: true,
          prompt_enhancement: true,
          project_config: true,
          project_folders: true,
          voice_words: true,
          memory: true,
          workflows: true,
          usage_model_merges: true,
          local_servers: true,
          browser_agent: true,
          home_widgets: true,
          app_appearance: true,
          devices: this.deviceHub.enabled,
          thread_groups: this.lifecycleSettings.thread_groups === true,
          ungroup_members: true,
          thread_moves: this.lifecycleSettings.thread_moves === true,
          // The mock machine was started by hand; it still updates from
          // here and restarts in place (ADR-161).
          self_update: {
            method: "daemon",
            blocked: null,
            allowed: true,
            busy: false,
            not_applied_version: null,
          },
          ...(this.hostLoad ? { host_load: this.hostLoad } : {}),
          machine_appearance: true,
          appearance: this.appearance,
          secrets: true,
          guarded_delete: true,
          guarded_revert: true,
          fs_search_cancel: true,
          fs_find_files: true,
          ping: true,
          // The demo daemon runs in this tab, on this device's clock.
          daemon_now: new Date().toISOString(),
          mcp_edits: true,
          thread_tail: true,
          idempotent_actions: true,
          subagent_launch: true,
        });
        return;
      case "force_stop_agent": {
        // A stop chosen for an agent that has since been replaced is refused.
        const named = this.hostLoad?.agents.find((agent) => agent.thread_id === body.thread_id);
        if (body.agent_id !== undefined && named && named.agent_id !== body.agent_id) {
          this.err(
            frame.id,
            "conflict",
            "That agent already ended; the thread's newer agent was left running.",
            null,
          );
          return;
        }
        this.ok(frame.id, { type: "ack" });
        // The stopped agent no longer counts once the machine reads again.
        const load = this.hostLoad;
        if (load) {
          this.hostLoad = {
            ...load,
            agents: load.agents.filter((agent) => agent.thread_id !== body.thread_id),
          };
          const next = this.hostLoad;
          setTimeout(
            () => this.handlers.onMessage(wire({ kind: "host_load_changed", load: next })),
            400,
          );
        }
        return;
      }
      case "set_machine_appearance": {
        this.appearance = body.appearance;
        this.ok(frame.id, { type: "machine_appearance", appearance: this.appearance });
        if (!this.disposed) {
          const pushed: ServerFrame = { kind: "machine_appearance", appearance: this.appearance };
          this.handlers.onMessage(wire(pushed));
        }
        return;
      }
      case "prepare_host_update": {
        // The mock machine runs the newest release: nothing to install.
        this.ok(frame.id, { type: "host_update", refused: null });
        const requestId = body.request_id;
        this.later(400, () => {
          if (this.disposed) return;
          this.handlers.onMessage(
            wire({
              kind: "host_update_event",
              event: {
                request_id: requestId,
                from_version: "2.7.0-mock",
                state: { stage: "up_to_date" },
              },
            }),
          );
        });
        return;
      }
      case "commit_host_update":
        this.ok(frame.id, { type: "host_update", refused: { kind: "not_prepared" } });
        return;
      case "cancel_host_update":
        this.ok(frame.id, { type: "host_update", refused: null });
        return;
      case "list_hosts":
        this.ok(frame.id, { type: "hosts", hosts: this.hosts });
        return;
      case "ping":
        this.ok(frame.id, { type: "ack" });
        return;
      case "list_threads": {
        if (this.holdLists) return;
        if (this.failLists) {
          this.err(frame.id, "unsupported", "Couldn’t reach buildbox.", "Showing 3 of 4 hosts.");
          return;
        }
        const filter = body.filter;
        const threads = [...this.threads.values()]
          .map((entry) => entry.summary)
          .filter((thread) => {
            if (!filter.include_snoozed && thread.snoozed_until) return false;
            if (filter.tabs.length > 0 && !filter.tabs.includes(thread.tab)) return false;
            if (filter.host && thread.host !== filter.host) return false;
            if (filter.harness && thread.harness !== filter.harness) return false;
            if (
              filter.search &&
              !thread.title.toLowerCase().includes(filter.search.toLowerCase())
            ) {
              return false;
            }
            return true;
          });
        this.ok(frame.id, { type: "threads", threads });
        return;
      }
      case "get_thread": {
        if (this.failThread && body.thread_id === "thr_e") {
          this.err(
            frame.id,
            "unsupported",
            `buildbox stopped answering at ${new Intl.DateTimeFormat(undefined, {
              hour: "2-digit",
              minute: "2-digit",
              hour12: false,
            }).format(new Date(Date.now() - 2 * HOUR))} while this turn was running.`,
            "The run may still be active there; nothing on this device was lost.",
          );
          return;
        }
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            `Thread ${body.thread_id} is not on this daemon.`,
            "Refresh the list.",
          );
          return;
        }
        const before = body.before_seq ?? Number.POSITIVE_INFINITY;
        const range = entry.wire.filter(
          (record) => record.seq > body.since_seq && record.seq < before,
        );
        const cut = body.tail_turns ? mockTailCut(range, body.tail_turns) : undefined;
        const events = cut === undefined ? range : range.filter((record) => record.seq > cut);
        this.ok(frame.id, {
          type: "thread",
          summary: entry.summary,
          events,
          next_seq: events.at(-1)?.seq ?? cut ?? body.since_seq,
          more: false,
          ...(cut === undefined ? {} : { earlier: cut + 1 }),
        });
        if (body.thread_id === "thr_b") this.startLiveStream(body.thread_id);
        return;
      }
      case "subscribe":
        this.ok(frame.id, { type: "subscribed", replay_through: this.wireHead() });
        return;
      case "create_thread": {
        if (this.originOffline && body.start_from_origin) {
          this.err(
            frame.id,
            "origin_unavailable",
            "could not reach the remote `origin`: network is unreachable",
            null,
          );
          return;
        }
        const id = `thr_new_${++this.created}`;
        const turnId = uid("turn");
        const now = Date.now();
        // A chat gets its own folder in the managed folder's chats folder, as
        // the daemon does.
        const slug =
          body.prompt
            .toLowerCase()
            .split(/[^a-z0-9]+/)
            .filter(Boolean)
            .slice(0, 5)
            .join("-") || "chat";
        const workspacePath = body.chat
          ? `${this.managedRoot ?? "/home/you/rein"}/chats/${slug}`
          : body.workspace_path;
        const thread: ThreadSummary = {
          thread_id: id,
          parent_thread_id: null,
          ...(body.start_id ? { start_id: body.start_id } : {}),
          host: body.host,
          harness: body.harness,
          ...(body.agent_id ? { agent_id: body.agent_id } : {}),
          title: body.prompt.split("\n")[0]?.slice(0, 56) || "New thread",
          ...(body.chat ? { chat: true } : {}),
          workspace_path: workspacePath,
          model: body.model,
          runtime_mode: body.runtime_mode,
          reasoning_efforts: [],
          reasoning_efforts_reported: false,
          models: [],
          ...(body.reasoning_effort ? { reasoning_effort: body.reasoning_effort } : {}),
          fast: body.fast,
          tab: "working",
          placed_by_user: false,
          pinned: false,
          snoozed_until: null,
          last_activity: new Date(now).toISOString(),
          agent_state: "queued",
          usage: usage(0, 0, 0, 0),
          needs_attention: false,
          pending_guest_requests: 0,
          unread: false,
          resume_at: null,
          rewind: "handoff",
          file_rewind: false,
          limit: null,
          ttft_ms: 0,
          context_window: 200_000,
          context_fill_percent: 0,
          queued_count: 0,
          queue_revision: 0,
          active_turn_id: turnId,
          steer: body.harness === "codex",
          ...(body.group && this.lifecycleSettings.thread_groups === true
            ? { group: { ...body.group, joined_at: new Date(now).toISOString() } }
            : {}),
        };
        this.threads.set(id, { summary: thread, events: [], wire: [] });
        this.ok(frame.id, {
          type: "thread_created",
          thread_id: id,
          turn_id: turnId,
          summary: thread,
        });
        this.later(260, () => this.emit(id, { type: "thread_upserted", ...thread }));
        this.later(520, () =>
          this.runTurn(id, body.prompt, turnId, this.attachmentsFor(body.attachments)),
        );
        return;
      }
      case "send_message": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            "That thread is no longer open.",
            "Reload the thread list.",
          );
          return;
        }
        const turnId = uid("turn");
        // Whatever the person sends answers the suggestion (ADR-143).
        if (entry.summary.suggested_prompt) {
          const { suggested_prompt: _answered, ...rest } = entry.summary;
          entry.summary = rest;
        }
        if (workingAgentState(entry.summary.agent_state)) {
          // A turn is running: the message waits in the durable queue.
          const message: QueuedMessage = {
            message_id: uid("qm"),
            text: body.text,
            attachments: this.attachmentsFor(body.attachments),
            queued_at: iso(),
            steerable: entry.summary.steer,
            delivery_unknown: false,
          };
          this.setMockQueue(body.thread_id, [...(entry.queued ?? []), message]);
          this.ok(frame.id, {
            type: "message_accepted",
            thread_id: body.thread_id,
            turn_id: turnId,
            seq: this.seq + 1,
            queued_message_id: message.message_id,
            unrecorded: false,
            steer_pending: false,
          });
          this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
          return;
        }
        this.ok(frame.id, {
          type: "message_accepted",
          thread_id: body.thread_id,
          turn_id: turnId,
          seq: this.seq + 1,
          unrecorded: false,
          steer_pending: false,
        });
        entry.summary = {
          // A message brings an archived thread back (ADR-274).
          ...(entry.summary.archived_at != null
            ? mockUnsettled(entry.summary, iso())
            : entry.summary),
          tab: "working",
          agent_state: "thinking",
          unread: false,
          last_activity: iso(),
        };
        this.later(120, () =>
          this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary }),
        );
        this.later(380, () =>
          this.runTurn(body.thread_id, body.text, turnId, this.attachmentsFor(body.attachments)),
        );
        return;
      }
      case "list_text_generators":
        this.ok(frame.id, { type: "text_generators", generators: [] });
        return;
      case "get_text_generation_settings":
        this.ok(frame.id, {
          type: "text_generation_settings",
          settings: this.textGenerationSettings,
        });
        return;
      case "set_text_generation_settings":
        this.textGenerationSettings = {
          title: body.settings.title,
          source_control:
            body.settings.source_control ?? this.textGenerationSettings.source_control,
        };
        this.ok(frame.id, {
          type: "text_generation_settings",
          settings: this.textGenerationSettings,
        });
        return;
      case "get_dictation_settings":
        this.ok(frame.id, { type: "dictation_settings", settings: this.dictationSettings });
        return;
      case "set_dictation_settings":
        if (body.settings.generator_id !== null) {
          this.err(
            frame.id,
            "not_found",
            "no such text generator",
            "The demo has no text generators to transcribe with.",
          );
          return;
        }
        this.dictationSettings = body.settings;
        this.ok(frame.id, { type: "dictation_settings", settings: this.dictationSettings });
        return;
      case "enhance_prompt":
        this.ok(frame.id, {
          type: "prompt_enhanced",
          text:
            demoGuide(body.prompt) ??
            `${body.prompt.trim()}\n\nExplain the changes and how to verify them.`,
        });
        return;
      case "transcribe_audio":
        this.err(
          frame.id,
          "unsupported",
          "dictation is off on this host",
          "The demo has no text generator to transcribe with.",
        );
        return;
      case "get_guest_settings":
        this.ok(frame.id, {
          type: "guest_settings",
          settings: { enabled: this.guestLinksEnabled },
        });
        return;
      case "set_guest_settings":
        this.guestLinksEnabled = body.enabled === true;
        this.ok(frame.id, {
          type: "guest_settings",
          settings: { enabled: this.guestLinksEnabled },
        });
        return;
      case "get_agent_alert_settings":
      case "set_agent_alert_settings":
        if (body.type === "set_agent_alert_settings") this.agentAlerts = body.enabled;
        this.ok(frame.id, {
          type: "agent_alert_settings",
          settings: { enabled: this.agentAlerts },
        });
        return;
      case "get_thread_lifecycle_settings":
        this.ok(frame.id, { type: "thread_lifecycle_settings", settings: this.lifecycleSettings });
        return;
      case "set_thread_lifecycle_settings": {
        // As the daemon does, a save without snooze options or the Thread
        // groups switch keeps the stored ones, and a switch change is
        // announced to every device (ADR-145).
        const groupsBefore = this.lifecycleSettings.thread_groups === true;
        this.lifecycleSettings = {
          ...body.settings,
          snooze_presets:
            body.settings.snooze_presets ?? this.lifecycleSettings.snooze_presets ?? [],
          thread_groups: body.settings.thread_groups ?? groupsBefore,
          // A save that leaves it out (an older client) keeps the stored value.
          suggest_next_prompt:
            body.settings.suggest_next_prompt ?? this.lifecycleSettings.suggest_next_prompt ?? true,
          keep_awake: body.settings.keep_awake ?? this.lifecycleSettings.keep_awake ?? true,
          max_active_subagents:
            body.settings.max_active_subagents ?? this.lifecycleSettings.max_active_subagents ?? 0,
        };
        this.ok(frame.id, { type: "thread_lifecycle_settings", settings: this.lifecycleSettings });
        // Turning suggestions off takes every offered one down (ADR-143).
        if (!this.lifecycleSettings.suggest_next_prompt) {
          for (const [threadId, entry] of this.threads) {
            if (!entry.summary.suggested_prompt) continue;
            const { suggested_prompt: _off, ...rest } = entry.summary;
            entry.summary = rest;
            this.emit(threadId, { type: "thread_upserted", ...entry.summary });
          }
        }
        if (this.lifecycleSettings.thread_groups !== groupsBefore) {
          this.handlers.onMessage(
            wire({
              kind: "thread_groups_changed",
              enabled: this.lifecycleSettings.thread_groups === true,
            }),
          );
        }
        return;
      }
      case "set_thread_moves_enabled": {
        this.lifecycleSettings = { ...this.lifecycleSettings, thread_moves: body.enabled };
        this.ok(frame.id, { type: "thread_lifecycle_settings", settings: this.lifecycleSettings });
        this.handlers.onMessage(wire({ kind: "thread_moves_changed", enabled: body.enabled }));
        return;
      }
      case "thread_move_options": {
        this.ok(frame.id, {
          type: "thread_move_options",
          reason: null,
          targets: [
            {
              computer: "mock-machine-orion",
              name: "orion",
              reason: null,
              projects: [
                { id: "api", path: "~/code/api" },
                { id: "api-next", path: "~/code/api-next" },
              ],
            },
            {
              computer: MOCK_ATLAS_MACHINE_ID,
              name: "atlas",
              reason: null,
              projects: [{ id: "api", path: "~/code/api" }],
            },
          ].filter(
            (target) => target.computer !== (this.computer?.machineId ?? MOCK_ATLAS_MACHINE_ID),
          ),
        });
        return;
      }
      case "cancel_thread_move":
      case "move_thread_to_computer": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) return;
        const { computer_move: _previous, ...rest } = entry.summary;
        entry.summary =
          body.type === "cancel_thread_move"
            ? rest
            : {
                ...rest,
                computer_move: {
                  id: "mock-move",
                  computer: body.computer,
                  name: body.computer === MOCK_ATLAS_MACHINE_ID ? "atlas" : "orion",
                  project_id: body.project_id,
                  phase: entry.summary.active_turn_id
                    ? { state: "pending" }
                    : { state: "failed", reason: "dirty" },
                },
              };
        this.ok(frame.id, { type: "thread_moved", summary: entry.summary });
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_groups_enabled": {
        // The Labs switch alone (ADR-145): every other setting stays.
        const groupsBefore = this.lifecycleSettings.thread_groups === true;
        this.lifecycleSettings = { ...this.lifecycleSettings, thread_groups: body.enabled };
        this.ok(frame.id, { type: "thread_lifecycle_settings", settings: this.lifecycleSettings });
        if (body.enabled !== groupsBefore) {
          this.handlers.onMessage(wire({ kind: "thread_groups_changed", enabled: body.enabled }));
        }
        return;
      }
      case "thread_goal": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            "That thread is no longer open.",
            "Reload the thread list.",
          );
          return;
        }
        const support = mockGoalSupport(entry.summary.harness);
        const current = entry.summary.goal ?? null;
        const now = new Date().toISOString();
        const command = body.command;
        let next: ThreadGoal | null = current;
        if (command.kind === "set") {
          if (!support) {
            this.err(
              frame.id,
              "conflict",
              "This thread's harness has no goals.",
              "/goal works with Claude Code, Codex and OpenCode.",
            );
            return;
          }
          next = {
            objective: command.objective.trim(),
            status: "active",
            driver: support.driver,
            turns: 0,
            ...(support.driver === "rein" ? { turn_cap: 20 } : {}),
            set_at: now,
            updated_at: now,
          };
        } else if (command.kind === "clear") {
          next = null;
        } else if (command.kind === "pause" || command.kind === "resume") {
          if (!current) {
            this.err(
              frame.id,
              "conflict",
              "This thread has no goal.",
              "Set one with /goal <what done looks like>.",
            );
            return;
          }
          if (current.driver !== "rein") {
            this.err(
              frame.id,
              "conflict",
              "Claude Code's own /goal cannot be paused or resumed.",
              "Send /goal clear to remove it, or send a message to go on with it.",
            );
            return;
          }
          const { halt: _halt, ...rest } = current;
          next =
            command.kind === "pause"
              ? { ...rest, status: "paused", halt: "paused", updated_at: now }
              : { ...rest, status: "active", turns: 0, updated_at: now };
        }
        if (command.kind !== "show") {
          const { goal: _old, ...rest } = entry.summary;
          entry.summary = next ? { ...rest, goal: next } : rest;
          this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        }
        this.ok(frame.id, { type: "thread_goal", goal: next });
        return;
      }
      case "list_harness_commands": {
        const thread = body.thread_id ? this.threads.get(body.thread_id)?.summary : undefined;
        const goals = mockGoalSupport(thread?.harness ?? body.harness);
        this.ok(frame.id, { type: "harness_commands", commands: [], ...(goals ? { goals } : {}) });
        return;
      }
      case "set_thread_group": {
        if (this.lifecycleSettings.thread_groups !== true) {
          this.err(
            frame.id,
            "conflict",
            "Thread groups is off on this computer.",
            "Turn it on in Settings → Labs → Thread groups",
          );
          return;
        }
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            "That thread is no longer open.",
            "Reload the thread list.",
          );
          return;
        }
        const { group: current, ...rest } = entry.summary;
        entry.summary = body.group
          ? {
              ...rest,
              group: {
                ...body.group,
                joined_at:
                  current?.id === body.group.id ? current.joined_at : new Date().toISOString(),
              },
            }
          : rest;
        this.ok(frame.id, { type: "ack" });
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "rename_thread_group":
      case "ungroup_threads": {
        if (this.lifecycleSettings.thread_groups !== true) {
          this.err(
            frame.id,
            "conflict",
            "Thread groups is off on this computer.",
            "Turn it on in Settings → Labs → Thread groups",
          );
          return;
        }
        const groupId = body.type === "rename_thread_group" ? body.group.id : body.group_id;
        let threads = 0;
        for (const [id, entry] of this.threads) {
          const current = entry.summary.group;
          if (current?.id !== groupId) continue;
          if (body.type === "rename_thread_group") {
            const newer =
              Date.parse(body.group.named_at) > Date.parse(current.named_at) ||
              (body.group.named_at === current.named_at && body.group.name > current.name);
            if (!newer) continue;
            entry.summary = {
              ...entry.summary,
              group: { ...current, name: body.group.name, named_at: body.group.named_at },
            };
          } else {
            if (body.thread_ids && !body.thread_ids.includes(id)) continue;
            // A late ungroup leaves threads that joined after its cutoff.
            if (
              body.joined_before &&
              Date.parse(current.joined_at) > Date.parse(body.joined_before)
            ) {
              continue;
            }
            const { group: _left, ...rest } = entry.summary;
            entry.summary = rest;
          }
          threads += 1;
          this.emit(id, { type: "thread_upserted", ...entry.summary });
        }
        this.ok(frame.id, { type: "thread_group_changed", threads });
        return;
      }
      case "set_thread_auto_settle":
      case "reorder_pinned_thread":
      case "reorder_active_thread": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        if (body.type === "reorder_active_thread") {
          entry.summary = { ...entry.summary, active_order_key: body.order_key };
          this.arrangeNeighbours("active_order_key", body.section_keys);
        } else if (body.type === "reorder_pinned_thread") {
          entry.summary = { ...entry.summary, pin_order_key: body.order_key };
          this.arrangeNeighbours("pin_order_key", body.section_keys);
        } else if (body.enabled) {
          const { auto_settle_disabled_at: _never, ...rest } = entry.summary;
          entry.summary = rest;
        } else {
          entry.summary = { ...entry.summary, auto_settle_disabled_at: iso() };
        }
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "get_git_settings":
        this.ok(frame.id, { type: "git_settings", settings: { fork_prs: this.gitForkPrs } });
        return;
      case "set_git_fork_prs_enabled":
        this.gitForkPrs = body.enabled === true;
        this.ok(frame.id, { type: "git_settings", settings: { fork_prs: this.gitForkPrs } });
        return;
      case "get_rewind_settings":
        this.ok(frame.id, {
          type: "rewind_settings",
          settings: { files_enabled: this.rewindFilesEnabled },
        });
        return;
      case "set_rewind_settings_enabled":
        this.rewindFilesEnabled = body.enabled === true;
        this.ok(frame.id, {
          type: "rewind_settings",
          settings: { files_enabled: this.rewindFilesEnabled },
        });
        return;
      case "rewind_plan": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            "That thread is no longer open.",
            "Reload the thread list.",
          );
          return;
        }
        if (!this.userItemAt(entry, body.before_item_id)) {
          this.err(
            frame.id,
            "invalid_request",
            "That message is not in the thread's current history.",
            "Reload the thread and try again.",
          );
          return;
        }
        // The mock's threads always use the bounded handoff, so the plan never
        // promises a native truncation the mock cannot do.
        this.ok(frame.id, {
          type: "rewind_plan",
          plan: {
            method: "handoff",
            files_enabled: this.rewindFilesEnabled,
            files_available: false,
            left_alone: [],
          },
        });
        return;
      }
      case "rewind_thread": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(
            frame.id,
            "not_found",
            "That thread is no longer open.",
            "Reload the thread list.",
          );
          return;
        }
        const found = this.userItemAt(entry, body.before_item_id);
        if (!found) {
          this.err(
            frame.id,
            "invalid_request",
            "That message is not in the thread's current history.",
            "Reload the thread and try again.",
          );
          return;
        }
        if (body.restore_files && !this.rewindFilesEnabled) {
          this.err(
            frame.id,
            "conflict",
            "restoring files is a Labs feature and is turned off on this machine",
            "Turn on Settings → Labs → Rewind files with Edit from here, or rewind only the conversation",
          );
          return;
        }
        // Fold the cut: the chosen message and everything after it leave the
        // thread, and the prompt returns to the composer.
        const kept = entry.events.slice(0, found.index);
        const keptEvents = new Set(kept);
        entry.events = kept;
        entry.wire = entry.wire.filter((record) => keptEvents.has(record.event));
        entry.summary = {
          ...entry.summary,
          tab: "done",
          agent_state: "done",
          unread: true,
          last_activity: iso(),
        };
        this.emit(body.thread_id, {
          type: "thread_rewound",
          thread_id: body.thread_id,
          before_item_id: body.before_item_id,
          files_restored: false,
          at: iso(),
        });
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        this.ok(frame.id, {
          type: "rewound",
          prompt: {
            thread_id: body.thread_id,
            before_item_id: body.before_item_id,
            prompt: found.text,
            attachments: found.attachments,
            files_restored: false,
            left_alone: [],
            method: "handoff",
          },
        });
        return;
      }
      case "queue_message": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(frame.id, "not_found", "That thread is no longer open.", "Reload the queue.");
          return;
        }
        const queued = [...(entry.queued ?? [])];
        const index = queued.findIndex((message) => message.message_id === body.message_id);
        if (index < 0) {
          this.err(
            frame.id,
            "conflict",
            "That message already started.",
            "The queue changed; nothing was sent twice.",
          );
          return;
        }
        switch (body.action.type) {
          case "edit":
            queued[index] = {
              ...(queued[index] as QueuedMessage),
              text: body.action.text,
              attachments: this.attachmentsFor(body.action.attachments),
            };
            break;
          case "remove":
            queued.splice(index, 1);
            break;
          case "move": {
            const target = body.action.direction === "up" ? index - 1 : index + 1;
            if (target >= 0 && target < queued.length) {
              const [moved] = queued.splice(index, 1);
              if (moved) queued.splice(target, 0, moved);
            }
            break;
          }
          case "send_now":
          case "steer": {
            const [moved] = queued.splice(index, 1);
            this.setMockQueue(body.thread_id, queued);
            const turn = uid("turn");
            this.ok(frame.id, {
              type: "queue_updated",
              thread_id: body.thread_id,
              queued: queued.slice(0, 100),
              total: queued.length,
              revision: entry.queueRevision ?? 0,
              seq: this.seq + 1,
              steer_declined: false,
            });
            if (moved) {
              this.later(120, () =>
                this.runTurn(body.thread_id, moved.text, turn, moved.attachments),
              );
            }
            this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
            return;
          }
        }
        this.setMockQueue(body.thread_id, queued);
        this.ok(frame.id, {
          type: "queue_updated",
          thread_id: body.thread_id,
          queued: queued.slice(0, 100),
          total: queued.length,
          revision: entry.queueRevision ?? 0,
          seq: this.seq + 1,
          steer_declined: false,
        });
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "get_thread_queue": {
        const entry = this.threads.get(body.thread_id);
        if (!entry) {
          this.err(frame.id, "not_found", "That thread is no longer open.", "Reload the queue.");
          return;
        }
        const queued = entry.queued ?? [];
        this.ok(frame.id, {
          type: "thread_queue",
          thread_id: body.thread_id,
          queued: queued.slice(body.offset, body.offset + 100),
          total: queued.length,
          next_offset: Math.min(queued.length, body.offset + 100),
          revision: entry.queueRevision ?? 0,
        });
        return;
      }
      case "get_secrets_status":
        this.ok(frame.id, {
          type: "secrets_status",
          status: {
            one_password: {
              installed: true,
              version: "2.31.0",
              mode: "desktop",
              signed_in: true,
              account: "my.1password.com",
            },
            delivered_files: 1,
          },
        });
        return;
      case "check_secret_reference": {
        const shape = /^op:\/\/[^/]+\/[^/]+\/[^/]+/.test(body.reference.trim());
        this.later(200, () =>
          this.ok(frame.id, {
            type: "secret_reference_checked",
            check: shape
              ? { ok: true }
              : {
                  ok: false,
                  problem: `1Password could not read ${body.reference.trim()}: it is not a 1Password reference like op://vault/item/field`,
                },
          }),
        );
        return;
      }
      case "answer_secret_request":
        this.ok(frame.id, { type: "ack" });
        this.later(60, () =>
          this.emit(body.thread_id, {
            type: "secret_request_resolved",
            thread_id: body.thread_id,
            request_id: body.request_id,
            status: body.answer.type === "save" ? "saved" : "declined",
          }),
        );
        // The thread stops waiting on the person, as the daemon records.
        this.later(60, () =>
          this.emit(body.thread_id, {
            type: "agent_state_changed",
            thread_id: body.thread_id,
            state: "thinking",
          }),
        );
        return;
      case "respond_approval": {
        const approval = this.approvals.get(body.approval_id);
        this.ok(frame.id, { type: "ack" });
        if (!approval) return;
        this.approvals.delete(body.approval_id);
        this.later(60, () =>
          this.emit(body.thread_id, {
            type: "approval_resolved",
            thread_id: body.thread_id,
            approval_id: body.approval_id,
            option_id: body.option_id ?? null,
            by_device: "mock-device",
          }),
        );
        if (body.decision !== "approve") {
          this.later(180, () => this.finishApproval(approval, false));
          return;
        }
        this.later(180, () => this.finishApproval(approval, true));
        return;
      }
      case "interrupt": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        const turn = [...entry.events]
          .reverse()
          .find(
            (event): event is Extract<Event, { type: "turn_started" }> =>
              event.type === "turn_started",
          );
        // A Stop for a turn that already ended leaves the newer one running,
        // as the daemon does (ADR-210).
        if (turn && body.turn_id !== undefined && body.turn_id !== turn.turn_id) return;
        if (turn) {
          this.emit(body.thread_id, {
            type: "turn_completed",
            thread_id: body.thread_id,
            turn_id: turn.turn_id,
            usage: entry.summary.usage,
            status: "interrupted",
          });
        }
        entry.summary = {
          ...entry.summary,
          tab: "done",
          agent_state: "done",
          unread: true,
          needs_attention: false,
          pending_guest_requests: 0,
          last_activity: iso(),
        };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_runtime_mode": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        entry.summary = { ...entry.summary, runtime_mode: body.mode };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_model": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        entry.summary = { ...entry.summary, model: body.model };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_reasoning_effort": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        entry.summary = {
          ...entry.summary,
          ...(body.effort ? { reasoning_effort: body.effort } : {}),
        };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_fast": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        entry.summary = { ...entry.summary, fast: body.fast };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "set_thread_tab": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        entry.summary = {
          ...entry.summary,
          tab: body.tab,
          pinned: body.tab === "working" ? body.pinned : false,
          unread: body.tab === "settled" ? false : entry.summary.unread,
          last_activity: iso(),
        };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "pin_group_member": {
        // ADR-145: a queued group pin, only while the thread is still in the group.
        const entry = this.threads.get(body.thread_id);
        if (
          !entry ||
          entry.summary.group?.id !== body.group_id ||
          entry.summary.pinned === body.pinned
        ) {
          this.ok(frame.id, { type: "ack" });
          return;
        }
        this.handle({
          ...frame,
          body: body.pinned
            ? { type: "pin_thread", thread_id: body.thread_id }
            : { type: "unpin_thread", thread_id: body.thread_id },
        });
        return;
      }
      case "archive_thread":
      case "unarchive_thread": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry || (entry.summary.archived_at != null) === (body.type === "archive_thread")) {
          return;
        }
        // As the daemon does (ADR-274): an archived thread is always settled,
        // and Restore returns it to Settled only if it was settled before.
        const { archived_at: _, ...rest } = entry.summary;
        const now = iso();
        if (body.type === "archive_thread") {
          entry.archivedFromSettled = rest.settled_override === "settled";
          entry.summary = {
            ...mockSettled(rest, now),
            ...(entry.archivedFromSettled && rest.settled_at
              ? { settled_at: rest.settled_at }
              : {}),
            archived_at: now,
          };
        } else {
          entry.summary = entry.archivedFromSettled ? rest : mockUnsettled(rest, now);
          entry.archivedFromSettled = false;
        }
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        return;
      }
      case "settle_thread":
      case "unsettle_thread":
      case "pin_thread":
      case "unpin_thread":
      case "visit_thread": {
        // ADR-056 placements on the mock's summaries: the daemon's lifecycle
        // owns the real rules; this only keeps the legacy tab, the pin and
        // the stored fields consistent for the UI.
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        const now = iso();
        const current = entry.summary;
        // Optional summary fields are absent, never `undefined`.
        const without = (
          summary: ThreadSummary,
          ...keys: (keyof ThreadSummary)[]
        ): ThreadSummary => {
          const copy: Partial<ThreadSummary> = { ...summary };
          for (const key of keys) delete copy[key];
          return copy as ThreadSummary;
        };
        switch (body.type) {
          case "settle_thread":
            // Settling an archived thread changes nothing: it is settled already.
            if (current.archived_at == null) entry.summary = mockSettled(current, now);
            break;
          case "unsettle_thread":
            entry.summary = mockUnsettled(current, now);
            break;
          case "pin_thread": {
            const pinned: ThreadSummary = {
              ...without(current, "settled_at", "archived_at", "snooze_until"),
              tab: current.tab === "settled" ? "done" : current.tab,
              pinned: true,
              pinned_at: current.pinned_at ?? now,
              snoozed_until: null,
              section: "pinned",
            };
            // Neighbour keys mean a drag, which also moves an existing pin.
            const key =
              body.section_keys || !current.pinned_at
                ? (body.order_key ?? current.pin_order_key)
                : current.pin_order_key;
            if (key != null) pinned.pin_order_key = key;
            if (current.settled_override === "settled") pinned.settled_override = "active";
            entry.summary = pinned;
            break;
          }
          case "unpin_thread":
            entry.summary = {
              ...without(current, "pinned_at", "pin_order_key"),
              pinned: false,
              section: current.working ? "working" : "active",
            };
            break;
          case "visit_thread":
            entry.summary = { ...current, unread: false, last_visited_at: now };
            break;
        }
        if ("placement" in body && body.placement) {
          entry.summary = intoActive(entry.summary, body.placement.order_key);
        }
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        if (body.type === "pin_thread") this.arrangeNeighbours("pin_order_key", body.section_keys);
        if ("placement" in body && body.placement) {
          this.arrangeNeighbours("active_order_key", body.placement.section_keys);
        }
        return;
      }
      case "snooze": {
        const entry = this.threads.get(body.thread_id);
        this.ok(frame.id, { type: "ack" });
        if (!entry) return;
        const { snooze_until: _stored, snoozed_at: _at, ...awake } = entry.summary;
        const snoozed: ThreadSummary = body.until
          ? { ...awake, snoozed_until: body.until, snooze_until: body.until, snoozed_at: iso() }
          : { ...awake, snoozed_until: null };
        entry.summary = body.placement
          ? intoActive(snoozed, body.placement.order_key)
          : { ...snoozed, section: mockSection(snoozed) };
        this.emit(body.thread_id, { type: "thread_upserted", ...entry.summary });
        this.arrangeNeighbours("active_order_key", body.placement?.section_keys);
        return;
      }
      case "terminal_shells": {
        const shell = (name: string, path: string, isDefault = false): TerminalShell => ({
          id: name,
          name,
          path,
          args: [],
          default: isDefault,
        });
        this.ok(frame.id, {
          type: "terminal_shells",
          shells: [
            shell("zsh", "/bin/zsh", true),
            shell("bash", "/bin/bash"),
            shell("fish", "/opt/homebrew/bin/fish"),
          ],
        });
        return;
      }
      case "terminal_open": {
        this.nextTerminal += 1;
        this.nextStream += 1;
        const info: TerminalInfo = {
          terminal_id: `term_mock_${this.nextTerminal}`,
          stream_id: this.nextStream,
          thread_id: body.thread_id,
          host: body.host,
          cwd: body.cwd,
          shell: body.shell ?? "/bin/zsh",
          cols: body.cols,
          rows: body.rows,
          alive: true,
          viewers: 1,
          exit: null,
        };
        const terminal: MockTerminal = { info, seq: 0, scrollback: "", line: "" };
        terminal.scrollback = this.prompt(terminal);
        this.terminals.set(info.terminal_id, terminal);
        this.ok(frame.id, { type: "terminal_opened", terminal: info });
        return;
      }
      case "terminal_attach": {
        const terminal = this.terminals.get(body.terminal_id);
        if (!terminal) {
          this.err(
            frame.id,
            "not_found",
            "That terminal is no longer open.",
            "Open a new terminal from the panel.",
          );
          return;
        }
        terminal.info = {
          ...terminal.info,
          cols: body.cols ?? terminal.info.cols,
          rows: body.rows ?? terminal.info.rows,
          viewers: 1,
        };
        this.ok(frame.id, {
          type: "terminal_attached",
          terminal: terminal.info,
          snapshot: terminal.scrollback,
          start_seq: terminal.seq,
        });
        return;
      }
      case "terminal_list": {
        const terminals = [...this.terminals.values()]
          .map((entry) => entry.info)
          .filter((info) => !body.thread_id || info.thread_id === body.thread_id);
        this.ok(frame.id, { type: "terminals", terminals });
        return;
      }
      case "terminal_resize": {
        const terminal = this.terminals.get(body.terminal_id);
        if (terminal) {
          terminal.info = { ...terminal.info, cols: body.cols, rows: body.rows };
        }
        this.ok(frame.id, { type: "ack" });
        return;
      }
      case "terminal_ack":
      case "terminal_detach": {
        this.ok(frame.id, { type: "ack" });
        return;
      }
      case "terminal_close": {
        const terminal = this.terminals.get(body.terminal_id);
        this.ok(frame.id, { type: "ack" });
        if (!terminal) return;
        this.terminals.delete(body.terminal_id);
        const exit: TerminalExit = { status: 0, signal: null, at: iso() };
        const notice = {
          terminal_id: body.terminal_id,
          thread_id: terminal.info.thread_id,
          exit,
        };
        this.handlers.onMessage(wire({ kind: "terminal_event", event: notice }));
        return;
      }
      case "local_servers":
        this.handleLocalServers(frame.id, body.request);
        return;
      case "browser": {
        // Demo mode's setting (ADR-148): its agents have no browser to drive.
        const request = body.request;
        if (
          request.type === "get_settings" ||
          request.type === "set_agent_access" ||
          request.type === "set_agent_scripts"
        ) {
          if (request.type === "set_agent_access") this.browserAgentAccess = request.enabled;
          if (request.type === "set_agent_scripts") this.browserAgentScripts = request.enabled;
          if (!this.browserAgentAccess) this.browserAgentScripts = false;
          this.ok(frame.id, {
            type: "browser_settings",
            settings: {
              agent_access: this.browserAgentAccess,
              scripts: this.browserAgentScripts,
            },
            editable: true,
          });
        } else {
          this.ok(frame.id, { type: "ack" });
        }
        return;
      }
      case "home_widgets": {
        const { view, changed } = this.homeWidgets.answer(body.request);
        this.ok(frame.id, { type: "home_widgets", view });
        if (changed && !this.disposed) {
          this.handlers.onMessage(wire({ kind: "home_widgets_changed", view }));
        }
        return;
      }
      case "app_appearance":
        // The app offers itself as to a real daemon. The demo's agents are
        // scripted and never ask how it looks, so no reply is waited for.
        if (body.request.type === "host") this.ok(frame.id, { type: "ack" });
        else {
          this.err(
            frame.id,
            "not_found",
            "no agent call is waiting for this reply",
            "The agent's call timed out; it can read the appearance again",
          );
        }
        return;
      case "devices":
        this.deviceHub.handle(body.request, {
          ok: (response) => this.ok(frame.id, response),
          err: (code, message, hint) => this.err(frame.id, code, message, hint),
          transient: (pushed) => {
            if (!this.disposed) this.handlers.onMessage(wire(pushed));
          },
          binary: (bytes) => {
            if (!this.disposed) this.handlers.onBinary?.(bytes);
          },
          later: (ms, run) => this.later(ms, run),
        });
        return;
      case "memory":
        this.memory.handle(body.request, {
          ok: (response) => this.ok(frame.id, response),
          err: (code, message, hint) => this.err(frame.id, code, message, hint),
          transient: (event) => this.sendTransient(event),
          threadTitle: (threadId) => this.threads.get(threadId)?.summary.title ?? null,
        });
        return;
      case "workflow":
        this.workflows ??= import("./mockWorkflows").then((module) => new module.MockWorkflows());
        void this.workflows.then((workflows) =>
          workflows.handle(body.request, {
            ok: (response) => this.ok(frame.id, response),
            err: (code, message, hint) => this.err(frame.id, code, message, hint),
            transient: (event) => this.sendTransient(event),
          }),
        );
        return;
      case "subagent": {
        const request = body.request;
        if (request.type === "list_subagents") {
          const views = [...this.subagents.values()]
            .filter(
              (view) =>
                (request.parent_thread === null ||
                  view.parent_thread_id === request.parent_thread) &&
                (request.include_finished ||
                  (view.state !== "completed" &&
                    view.state !== "cancelled" &&
                    view.state !== "failed" &&
                    view.state !== "budget_exceeded")),
            )
            .sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at));
          this.ok(frame.id, { type: "subagents", subagents: views });
          return;
        }
        if (request.type === "get_subagent") {
          const view = this.subagents.get(request.subagent_id);
          if (!view) {
            this.err(frame.id, "not_found", "That subagent is gone.", null);
            return;
          }
          this.ok(frame.id, { type: "subagent", subagent: view });
          return;
        }
        if (request.type === "cancel_subagent") {
          const view = this.subagents.get(request.subagent_id);
          if (!view) {
            this.err(frame.id, "not_found", "That subagent is gone.", null);
            return;
          }
          const terminal =
            view.state === "completed" ||
            view.state === "cancelled" ||
            view.state === "failed" ||
            view.state === "budget_exceeded";
          if (!terminal) {
            view.state = "cancelled";
            view.agent_state = "idle";
            view.finished_at = iso();
            view.progress = { ...view.progress, current: null };
            this.emitSubagent(view, "subagent_finished");
          }
          this.ok(frame.id, { type: "subagent", subagent: view });
          return;
        }
        if (request.type === "stop_native_subagent") {
          const entry = this.threads.get(request.thread_id);
          const last = [...(entry?.events ?? [])]
            .reverse()
            .find(
              (event) =>
                event.type === "native_subagent_updated" &&
                event.subagent.task_id === request.task_id,
            );
          if (last?.type !== "native_subagent_updated") {
            this.err(frame.id, "not_found", "That subagent is gone.", null);
            return;
          }
          this.ok(frame.id, { type: "ack" });
          if (last.subagent.status === "running" || last.subagent.status === "awaiting_approval") {
            this.emit(request.thread_id, {
              ...last,
              subagent: { ...last.subagent, status: "stopped", finished_at: iso() },
            });
          }
          return;
        }
        if (request.type === "get_native_subagent_transcript") {
          const entry = this.threads.get(request.thread_id);
          const last = [...(entry?.events ?? [])]
            .reverse()
            .find(
              (event) =>
                event.type === "native_subagent_updated" &&
                event.subagent.task_id === request.task_id,
            );
          if (last?.type !== "native_subagent_updated") {
            this.ok(frame.id, {
              type: "native_subagent_transcript",
              transcript: {
                task_id: request.task_id,
                entries: [],
                found: false,
                truncated: false,
                cursor: 0,
                partial: false,
              },
            });
            return;
          }
          this.ok(frame.id, {
            type: "native_subagent_transcript",
            transcript: mockNativeTranscript(last.subagent),
          });
          return;
        }
        if (request.type === "stop_nested_subagent") {
          // The mock runs no nested subagents on other computers.
          this.err(frame.id, "not_found", "That nested subagent is gone.", null);
          return;
        }
        if (request.type === "follow_up_subagent") {
          const current = this.subagents.get(request.subagent_id);
          if (!current) {
            this.err(frame.id, "not_found", "That subagent is gone.", null);
            return;
          }
          if (!["completed", "failed", "cancelled", "budget_exceeded"].includes(current.state)) {
            this.err(frame.id, "conflict", "The subagent is still working.", null);
            return;
          }
          if (this.refusedAtSubagentLimit(frame.id, current.parent_thread_id)) return;
          const next: SubagentView = {
            ...current,
            state: "starting",
            agent_state: "thinking",
            started_at: iso(),
            finished_at: null,
            result: null,
            progress: {
              turns_started: 0,
              turns_completed: 0,
              tokens: 0,
              elapsed_ms: 0,
              current: "working",
            },
          };
          this.subagents.set(next.subagent_id, next);
          this.emitSubagent(next, "subagent_spawned");
          this.ok(frame.id, { type: "subagent", subagent: next });
          this.advanceSubagent(next.subagent_id);
          return;
        }
        const launch = request.request.launch;
        // As the daemon: a resent request answers with the child it started.
        const resent = launch?.request_id
          ? [...this.subagents.values()].find(
              (view) =>
                view.parent_thread_id === request.request.parent_thread &&
                view.launch?.request_id === launch.request_id,
            )
          : undefined;
        if (resent) {
          this.ok(frame.id, { type: "subagent", subagent: resent });
          return;
        }
        if (this.refusedAtSubagentLimit(frame.id, request.request.parent_thread)) return;
        const parent = this.threads.get(request.request.parent_thread);
        const task = request.request.task.trim() || "Untitled delegation";
        const view = makeSubagent({
          subagent_id: uid("sa"),
          parent_thread_id: request.request.parent_thread,
          task,
          harness: request.request.harness ?? parent?.summary.harness ?? "claude_code",
          host: request.request.host ?? parent?.summary.host ?? this.hosts[0]?.host_id ?? "atlas",
          // As the daemon: only an absent or blank model inherits, and only
          // on the parent's harness; another harness runs its own default.
          model:
            request.request.model?.trim() ||
            (parent &&
            (request.request.harness ?? parent.summary.harness) === parent.summary.harness
              ? parent.summary.model
              : "default"),
          isolation: request.request.isolation,
          workspace_path: parent?.summary.workspace_path ?? "/home/you/code/rein",
          context: request.request.context,
          budget: {
            max_turns: request.request.budget.max_turns ?? 20,
            max_wall_time_secs: request.request.budget.max_wall_time_secs ?? 900,
            max_tokens: request.request.budget.max_tokens ?? 50_000,
          },
          ...(launch ? { launch } : {}),
          state: "starting",
          created_at: iso(),
          progress: {
            turns_started: 0,
            turns_completed: 0,
            tokens: 0,
            elapsed_ms: 0,
            current: "Preparing workspace",
          },
        });
        this.subagents.set(view.subagent_id, view);
        this.emitSubagent(view, "subagent_spawned");
        this.ok(frame.id, { type: "subagent", subagent: view });
        this.advanceSubagent(view.subagent_id);
        return;
      }
      case "begin_upload": {
        if (body.size > 50 * 1024 * 1024) {
          this.err(
            frame.id,
            "invalid_request",
            `${body.name} is larger than the 50 MiB attachment limit.`,
            "Compress it or split it into smaller files.",
          );
          return;
        }
        const upload: MockUpload = {
          uploadId: uid("upload"),
          streamId: this.nextStream++,
          name: body.name,
          size: body.size,
          mimeHint: body.mime_hint,
          chunks: [],
          received: 0,
          nextSeq: 0,
          committed: null,
        };
        this.uploads.set(upload.uploadId, upload);
        this.uploadsByStream.set(upload.streamId, upload.uploadId);
        this.ok(frame.id, {
          type: "upload_started",
          upload: {
            upload_id: upload.uploadId,
            stream_id: upload.streamId,
            chunk_size: 1024 * 1024,
          },
        });
        return;
      }
      case "commit_upload": {
        const upload = this.uploads.get(body.upload_id);
        if (!upload) {
          this.err(
            frame.id,
            "not_found",
            "That upload is no longer open.",
            "Attach the file again.",
          );
          return;
        }
        const id = body.blake3;
        if (!upload.committed) {
          const bytes = new Uint8Array(upload.received);
          let offset = 0;
          for (const chunk of upload.chunks) {
            bytes.set(chunk, offset);
            offset += chunk.length;
          }
          const name = upload.name.split(/[\\/]/).pop()?.trim() || "attachment";
          this.blobs.set(id, {
            bytes,
            name,
            mime: upload.mimeHint ?? "application/octet-stream",
            size: bytes.length,
            created_at: iso(),
          });
          upload.committed = id;
        }
        const blob = this.blobs.get(id);
        if (!blob) {
          this.err(frame.id, "internal", "The mock blob was not stored.", "Try again.");
          return;
        }
        this.ok(frame.id, { type: "upload_committed", blob: this.blobInfo(id, blob) });
        return;
      }
      case "query_upload": {
        const upload = this.uploads.get(body.upload_id);
        if (!upload) {
          this.err(frame.id, "not_found", "That upload is no longer open.", "Attach it again.");
          return;
        }
        this.ok(frame.id, {
          type: "upload_status",
          upload: {
            upload_id: upload.uploadId,
            stream_id: upload.streamId,
            received_bytes: upload.received,
            size: upload.size,
            committed: upload.committed,
          },
        });
        return;
      }
      case "abort_upload": {
        const upload = this.uploads.get(body.upload_id);
        if (upload) {
          this.uploads.delete(body.upload_id);
          this.uploadsByStream.delete(upload.streamId);
        }
        this.ok(frame.id, { type: "ack" });
        return;
      }
      case "get_blob": {
        const blob = this.blobs.get(body.id);
        const offset = body.range?.offset ?? 0;
        if (!blob || offset > blob.bytes.length) {
          this.err(
            frame.id,
            "not_found",
            "That attachment is no longer stored.",
            "Ask for it to be sent again.",
          );
          return;
        }
        // A probe asks for zero bytes. A resumed download asks for just the
        // missing suffix and numbers its chunks from zero again.
        const length = body.range?.length ?? blob.bytes.length - offset;
        const bytes = blob.bytes.subarray(offset, offset + length);
        const streamId = this.nextStream++;
        this.ok(frame.id, {
          type: "blob",
          download: {
            id: body.id,
            name: blob.name,
            mime: blob.mime,
            size: bytes.length,
            offset,
            stream_id: streamId,
            thumbnail: body.thumbnail,
          },
        });
        if (bytes.length > 0) this.streamBlob(streamId, bytes);
        return;
      }
      case "resolve_message_image": {
        // The demo thread's agent shows one image; any other path is gone.
        const name = body.path.split(/[\\/]/).pop() ?? body.path;
        const blob = name === DEMO_IMAGE_NAME ? this.blobs.get(DEMO_IMAGE_ID) : undefined;
        this.ok(frame.id, {
          type: "message_image",
          image: blob
            ? {
                state: "ready",
                blob: {
                  id: DEMO_IMAGE_ID,
                  name: blob.name,
                  mime: blob.mime,
                  size: blob.size,
                  created_at: blob.created_at,
                  has_thumbnail: false,
                },
              }
            : { state: "unavailable", reason: "missing", name },
        });
        return;
      }
      case "mcp": {
        this.handleMcp(frame.id, body.request);
        return;
      }
      case "mcp_list": {
        this.ok(frame.id, { type: "mcp_servers", servers: this.mcpViews() });
        return;
      }
      case "mcp_remove": {
        this.mcpServers = this.mcpServers.filter((server) => server.name !== body.name);
        this.ok(frame.id, { type: "ack" });
        return;
      }
      case "get_usage":
        this.ok(frame.id, { type: "usage_report", report: this.usageReport(body) });
        return;
      case "get_limits":
        this.ok(frame.id, { type: "limits", report: this.limitsReport() });
        return;
      case "get_account_limits":
        if (body.refresh) {
          // A fresh read answers and is pushed to every client, like the daemon's.
          const report = this.accountLimitsReport(0);
          this.ok(frame.id, { type: "account_limits", report });
          this.sendAccountLimits(report);
          this.scheduleAccountLimitsPush();
        } else {
          this.ok(frame.id, { type: "account_limits", report: this.accountLimitsReport() });
          if (!this.accountLimitsPushArmed) this.scheduleAccountLimitsPush();
        }
        return;
      case "get_usage_prices":
        this.ok(frame.id, { type: "usage_prices", prices: this.usagePrices() });
        return;
      case "set_usage_prices": {
        // A Map, so a model named "__proto__" is a key like any other.
        const next = new Map(Object.entries(this.usagePriceOverrides));
        for (const [model, price] of Object.entries(body.changes)) {
          const id = trimModelId(model);
          if (!id) {
            this.err(frame.id, "invalid_request", "a custom price needs a model id", null);
            return;
          }
          if (price) next.set(id, price);
          else next.delete(id);
        }
        this.usagePriceOverrides = Object.fromEntries(next);
        this.ok(frame.id, { type: "usage_prices", prices: this.usagePrices() });
        return;
      }
      case "set_hidden_usage_models": {
        const next = new Set(this.usageHiddenModels);
        const entries: Array<[string, boolean]> = [];
        for (const [model, hidden] of Object.entries(body.changes)) {
          const id = trimModelId(model);
          if (!id) {
            this.err(frame.id, "invalid_request", "a model setting needs a model id", null);
            return;
          }
          entries.push([id, Boolean(hidden)]);
        }
        // Like the daemon: a merged row whose members changed since, or an
        // Undo of a hide that is no longer the last word on a model, saves
        // nothing.
        if (body.seen_rows) {
          const current = effectiveModelMerges(this.usageModelMerges, this.ranModels());
          const stale = checkSeenRows(
            current,
            entries.map(([id]) => id),
            body.seen_rows,
          );
          if (stale) {
            this.err(frame.id, "conflict", stale, "Check the rows again and try once more");
            return;
          }
        }
        if (body.hidden_by !== undefined) {
          if (entries.some(([, hidden]) => hidden)) {
            this.err(frame.id, "invalid_request", "an Undo of a hide only shows models", null);
            return;
          }
          const moved = entries.find(([id]) => this.usageHiddenMarks.get(id) !== body.hidden_by);
          if (moved) {
            this.err(
              frame.id,
              "conflict",
              `${moved[0]} was shown or hidden again since it was hidden; nothing was changed`,
              "Check the rows again and try once more",
            );
            return;
          }
        }
        this.usageHideCount += 1;
        const mark = `hide_${this.usageHideCount}`;
        // Like the daemon, the answer names what this change actually changed.
        const changed: string[] = [];
        for (const [id, hidden] of entries) {
          if (next.has(id) !== hidden) changed.push(id);
          if (hidden) {
            next.add(id);
            this.usageHiddenMarks.set(id, mark);
          } else {
            next.delete(id);
            this.usageHiddenMarks.delete(id);
          }
        }
        this.usageHiddenModels = next;
        this.ok(frame.id, {
          type: "usage_prices",
          prices: this.usagePrices(),
          changed: [...new Set(changed)].sort(),
          ...(entries.some(([, hidden]) => hidden) ? { mark } : {}),
        });
        return;
      }
      case "set_usage_model_merges": {
        const ran = this.ranModels();
        const current = effectiveModelMerges(this.usageModelMerges, ran);
        const named = Object.keys(body.changes);
        // Like the daemon: a stale view is told so before any rule.
        const stale = body.seen_rows ? checkSeenRows(current, named, body.seen_rows) : null;
        if (stale) {
          this.err(frame.id, "conflict", stale, "Check the rows again and try once more");
          return;
        }
        const planned = planModelMerges(current, body.changes, ran);
        if (typeof planned === "string") {
          this.err(frame.id, "invalid_request", planned, null);
          return;
        }
        const strayed = body.seen_rows ? checkPlanMovesOnlyNamed(current, planned, named) : null;
        if (strayed) {
          this.err(frame.id, "conflict", strayed, "Check the rows again and try once more");
          return;
        }
        this.usageModelMerges = planned;
        // Own entries, so a model named "__proto__" is a key like any other.
        const changed = Object.fromEntries(
          [...new Set([...current.keys(), ...planned.keys()])].flatMap((model) => {
            const before = current.get(model) ?? null;
            const after = planned.get(model) ?? null;
            return before === after ? [] : [[model, { before, after }] as const];
          }),
        );
        this.ok(frame.id, {
          type: "usage_model_merges",
          prices: this.usagePrices(),
          changed,
        });
        return;
      }
      case "get_account_limits_settings":
        this.ok(frame.id, {
          type: "account_limits_settings",
          settings: { refresh_interval: this.accountLimitsInterval },
        });
        return;
      case "set_account_limits_settings":
        this.accountLimitsInterval = body.settings.refresh_interval;
        this.scheduleAccountLimitsPush();
        this.ok(frame.id, {
          type: "account_limits_settings",
          settings: { refresh_interval: this.accountLimitsInterval },
        });
        return;
      case "pairing_confirmations":
        this.ok(frame.id, { type: "pairing_confirmations", confirmations: [] });
        return;
      case "confirm_pairing":
        this.ok(frame.id, { type: "ack" });
        return;
      case "get_network_access":
        this.ok(frame.id, this.networkSnapshot());
        return;
      case "set_network_access": {
        this.networkAccess.enabled = body.enabled;
        this.ok(frame.id, this.networkSnapshot());
        return;
      }
      case "create_direct_pairing": {
        if (!this.networkAccess.enabled) {
          this.err(
            frame.id,
            "conflict",
            "Turn on network access first",
            "Enable it above, then try again.",
          );
          return;
        }
        const requested = body.scopes.length > 0 ? body.scopes : PAIR_SCOPE_ORDER;
        const held = new Set<PairScope>(["view", ...requested]);
        const scopes = PAIR_SCOPE_ORDER.filter((scope) => held.has(scope));
        const expiresAt = Math.floor((Date.now() + 10 * 60_000) / 1_000);
        const addresses = this.networkAddresses();
        const primary = addresses[0] ?? "192.168.1.24:47810";
        const secondary = addresses[1] ?? "100.101.7.42:47810";
        this.ok(frame.id, {
          type: "direct_pairing_offer",
          uri:
            `rein://pair?e=${encodeURIComponent(primary)}` +
            `&d=${"ab".repeat(32)}&p=${"cd".repeat(32)}` +
            `&a=${encodeURIComponent(secondary)}&l=This%20computer`,
          expires_at: expiresAt,
          addresses,
          scopes,
        });
        return;
      }
      case "cancel_direct_pairing":
        this.ok(frame.id, { type: "ack" });
        return;
      case "list_direct_devices":
        this.ok(frame.id, { type: "direct_devices", devices: this.directDevices });
        return;
      case "revoke_direct_device": {
        const before = this.directDevices.length;
        this.directDevices = this.directDevices.filter((device) => device.key !== body.key);
        if (this.directDevices.length === before) {
          this.err(
            frame.id,
            "not_found",
            "no device paired directly with that key",
            "Refresh the paired devices list; it may already be removed",
          );
          return;
        }
        this.ok(frame.id, { type: "direct_devices", devices: this.directDevices });
        return;
      }
      case "list_resets":
        this.ok(frame.id, {
          type: "resets",
          resets: { schedules: this.schedules, history: this.limitHistory } satisfies Resets,
        });
        return;
      case "cancel_resume": {
        this.schedules = this.schedules.filter((schedule) => schedule.thread_id !== body.thread_id);
        const thread = this.threads.get(body.thread_id);
        if (thread) {
          thread.summary = { ...thread.summary, resume_at: null };
          this.emit(body.thread_id, { type: "thread_upserted", ...thread.summary });
        }
        this.sendUsage({ type: "schedule_changed", schedule: null });
        this.ok(frame.id, { type: "resume_changed", schedule: null });
        return;
      }
      case "resume_now": {
        this.schedules = this.schedules.filter((schedule) => schedule.thread_id !== body.thread_id);
        const thread = this.threads.get(body.thread_id);
        if (thread) {
          thread.summary = {
            ...thread.summary,
            resume_at: null,
            rewind: "handoff",
            file_rewind: false,
            agent_state: "thinking",
            tab: "working",
          };
          this.emit(body.thread_id, { type: "thread_upserted", ...thread.summary });
        }
        this.sendUsage({ type: "schedule_changed", schedule: null });
        this.ok(frame.id, { type: "resume_changed", schedule: null });
        return;
      }
      case "list_failover_options": {
        const thread = this.threads.get(body.thread_id);
        const current = thread?.summary.model ?? "";
        const family = current.split("-")[0] ?? "";
        const options = MOCK_PROXY_MODELS.filter((model) => model.id !== current)
          .sort((a, b) => Number(!a.id.startsWith(family)) - Number(!b.id.startsWith(family)))
          .map((model) => ({
            model: model.id,
            account: "anthropic-work.json" as string | null,
            account_label: "anthropic-work" as string | null,
            reason: model.id.startsWith(family)
              ? `same family as ${current} and not cooling down`
              : `${current} was limited; this model has no active cooldown`,
          }));
        this.ok(frame.id, {
          type: "failover_options",
          options: {
            thread_id: body.thread_id,
            current_model: current,
            default: options[0] ?? null,
            options,
            unavailable: options.length === 0 ? "Every other model is cooling down" : null,
          },
        });
        return;
      }
      case "fail_over": {
        const thread = this.threads.get(body.thread_id);
        this.schedules = this.schedules.filter((schedule) => schedule.thread_id !== body.thread_id);
        if (thread) {
          thread.summary = {
            ...thread.summary,
            model: body.model ?? thread.summary.model,
            resume_at: null,
            rewind: "handoff",
            file_rewind: false,
            agent_state: "thinking",
            tab: "working",
          };
          this.emit(body.thread_id, { type: "thread_upserted", ...thread.summary });
        }
        this.sendUsage({ type: "schedule_changed", schedule: null });
        this.ok(frame.id, { type: "resume_changed", schedule: null });
        return;
      }
      case "set_auto_resume_policy":
        this.resumePolicy = body.policy;
        this.ok(frame.id, { type: "ack" });
        return;
      case "list_projects":
        this.ok(frame.id, { type: "projects", projects: this.projects });
        return;
      case "add_project":
        this.addProject(frame.id, body.host, body.source, body.name);
        return;
      case "set_computer_name": {
        const host = this.computer?.host ?? "atlas";
        const name = body.name?.trim() || null;
        // The daemon's rule: 64 characters and 120 bytes.
        if (
          name !== null &&
          ([...name].length > 64 || new TextEncoder().encode(name).length > 120)
        ) {
          this.err(
            frame.id,
            "invalid_request",
            "a computer's name can be at most 64 characters (120 bytes)",
            null,
          );
          return;
        }
        mockComputerNames.set(host, name);
        const now = this.computerName();
        this.ok(frame.id, { type: "computer_name", name: now, custom: name !== null });
        this.sendTransient({ type: "hosts_changed", hosts: this.hosts, computer_name: now });
        return;
      }
      case "rename_project": {
        const project = this.projects.find((entry) => entry.id === body.project_id);
        if (!project) {
          this.err(frame.id, "not_found", `no project ${body.project_id}`, null);
          return;
        }
        project.name = body.name.trim() || project.name;
        this.ok(frame.id, { type: "project", project: { ...project } });
        return;
      }
      case "remove_project":
        this.projects = this.projects.filter((entry) => entry.id !== body.project_id);
        this.ok(frame.id, { type: "ack" });
        return;
      case "start_project_clone":
        this.startClone(
          frame.id,
          body.host,
          body.url,
          body.parent,
          body.folder,
          body.name,
          body.submission_id,
        );
        return;
      case "cancel_project_clone": {
        const clone = this.clones.get(body.clone_id);
        if (!clone) {
          this.err(frame.id, "not_found", `no clone ${body.clone_id} on this host`, null);
          return;
        }
        if (clone.state === "running") {
          this.folders.delete(clone.path);
          this.updateClone(clone.clone_id, {
            state: "cancelled",
            stalled: false,
            bytes_per_second: null,
            finished_at: iso(),
          });
        }
        this.ok(frame.id, {
          type: "project_clone",
          clone: this.clones.get(body.clone_id) ?? clone,
        });
        return;
      }
      case "list_project_clones":
        this.ok(frame.id, { type: "project_clones", clones: [...this.clones.values()] });
        return;
      case "voice_words": {
        const reply = this.voiceWords.answer(body.request);
        if (!reply) {
          this.err(
            frame.id,
            "not_found",
            "no such text generator",
            "The demo has no text generators to clean up a transcript with.",
          );
          return;
        }
        this.ok(frame.id, reply);
        return;
      }
      case "project_folders": {
        const view = this.projectFolders.answer(body.request);
        if (!view) {
          this.err(
            frame.id,
            "conflict",
            "this project's folders changed somewhere else",
            "Look at the current list, then make the change again.",
          );
          return;
        }
        this.ok(frame.id, { type: "project_folders", view });
        return;
      }
      case "get_project_config":
        this.ok(frame.id, {
          type: "project_config",
          view: this.projectConfig.view(body.host, body.path),
        });
        return;
      case "set_project_config_trust": {
        if (this.projectConfig.trust(body.path, body.hash, body.worktree_commands) === "changed") {
          this.err(
            frame.id,
            "conflict",
            "rein.json changed since you reviewed it",
            "Review the file again before approving it",
          );
          return;
        }
        this.ok(frame.id, {
          type: "project_config",
          view: this.projectConfig.view(body.host, body.path),
        });
        return;
      }
      case "set_project_config_overrides":
        this.projectConfig.setOverrides(body.path, body.overrides);
        this.ok(frame.id, {
          type: "project_config",
          view: this.projectConfig.view(body.host, body.path),
        });
        return;
      case "get_project_config_defaults":
        this.ok(frame.id, {
          type: "project_config_defaults",
          defaults: this.projectConfig.getDefaults(),
        });
        return;
      case "set_project_config_defaults":
        this.projectConfig.setDefaults(body.defaults);
        this.ok(frame.id, { type: "project_config_defaults", defaults: body.defaults });
        return;
      case "list_project_action_runs":
        this.ok(frame.id, {
          type: "project_action_runs",
          runs: this.projectConfig.list(body.thread_id),
        });
        return;
      case "run_project_action": {
        const found = this.projectConfig.action(body.path, body.action, body.hash);
        if ("refused" in found) {
          const words = {
            forbidden: [
              "rein.json is not approved on this computer",
              "Review its commands and approve the file first",
            ],
            conflict: ["rein.json changed since you last saw it", "Review the file again"],
            not_found: [
              `rein.json has no action named ${body.action}`,
              "Open the actions menu again",
            ],
          }[found.refused];
          this.err(frame.id, found.refused, words[0] ?? "", words[1] ?? null);
          return;
        }
        this.nextTerminal += 1;
        this.nextStream += 1;
        const action = found.action;
        const info: TerminalInfo = {
          terminal_id: `term_mock_${this.nextTerminal}`,
          stream_id: this.nextStream,
          thread_id: body.thread_id,
          host: body.host,
          cwd: body.path,
          shell: "/bin/zsh",
          cols: body.cols,
          rows: body.rows,
          alive: true,
          viewers: 0,
          exit: null,
        };
        const terminal: MockTerminal = { info, seq: 0, scrollback: "", line: "" };
        terminal.scrollback = `${this.prompt(terminal)}${action.command}\r\n${this.projectConfig.output(action.command)}`;
        this.terminals.set(info.terminal_id, terminal);
        const run = this.projectConfig.record({
          host: body.host,
          ...(body.thread_id ? { thread_id: body.thread_id } : {}),
          action: action.name,
          command: action.command,
          trigger: "manual",
          cwd: body.path,
          terminal_id: info.terminal_id,
          started_at: iso(),
          ...(action.preview_url ? { preview_url: action.preview_url } : {}),
          ...(action.auto_open_preview ? { open_preview: true } : {}),
        });
        this.ok(frame.id, { type: "project_action_run", run });
        return;
      }
      case "get_project_settings":
        this.ok(frame.id, { type: "project_settings", settings: this.projectSettings() });
        return;
      case "set_project_settings": {
        const root = body.managed_root?.trim() ? this.expand(body.managed_root) : null;
        if (root && !root.startsWith("/")) {
          this.err(
            frame.id,
            "invalid_request",
            `${body.managed_root} is not an absolute path`,
            "Start the path with / or ~.",
          );
          return;
        }
        this.managedRoot = root === "/home/you/rein" ? null : root;
        this.ok(frame.id, { type: "project_settings", settings: this.projectSettings() });
        return;
      }
      case "browse_directories": {
        const listing = this.browse(body.path);
        if (!listing) {
          this.err(
            frame.id,
            "invalid_request",
            `cannot open ${body.path}`,
            "Check the path, or start from your home folder.",
          );
          return;
        }
        this.ok(frame.id, { type: "directories", listing });
        return;
      }
      case "list_harness_models": {
        const asked = (catalog: HarnessModelCatalog) =>
          !body.agent_id || catalog.agent_id === body.agent_id;
        const catalogs = this.harnessModelCatalogs(body.harness).filter(asked);
        this.ok(frame.id, {
          type: "harness_models",
          catalogs: catalogs.map((catalog) =>
            body.refresh ? { ...catalog, refreshing: true } : catalog,
          ),
          models:
            body.harness && body.harness !== "acp"
              ? (catalogs[0]?.models.map((model) => model.id) ?? [])
              : [],
        });
        if (body.refresh) {
          // A refresh settles as an event a moment later, like the daemon's.
          this.later(600, () => {
            for (const catalog of this.harnessModelCatalogs(body.harness).filter(asked)) {
              this.sendHarnessModels(catalog);
            }
          });
        }
        return;
      }
      case "list_harness_versions":
        this.ok(frame.id, { type: "harness_versions", harnesses: this.harnessVersions });
        return;
      case "hold_installs_for_restart":
        this.ok(frame.id, { type: "install_hold", held: true, installs_running: 0 });
        return;
      case "release_install_hold":
        this.ok(frame.id, { type: "ack" });
        return;
      case "update_harness":
        this.updateHarness(frame.id, body.harness);
        return;
      case "install_harness":
        this.installHarness(frame.id, body.harness);
        return;
      case "list_acp_agents":
        this.ok(frame.id, { type: "acp_agents", agents: this.acpAgents });
        return;
      case "get_acp_agent": {
        const agent = this.acpSpecs.get(body.id);
        if (!agent) {
          this.err(frame.id, "not_found", `no ACP agent \`${body.id}\``, "Reload the list.");
          return;
        }
        this.ok(frame.id, { type: "acp_agent_spec", agent });
        return;
      }
      case "add_acp_agent": {
        if (this.acpAgents.some((agent) => agent.id === body.agent.id)) {
          this.err(
            frame.id,
            "invalid_request",
            `an ACP agent with id \`${body.agent.id}\` already exists`,
            "Choose another instance id.",
          );
          return;
        }
        const agent = mockAcpAgent(body.agent);
        this.acpAgents = [...this.acpAgents, agent];
        this.acpSpecs.set(agent.id, body.agent);
        this.ok(frame.id, { type: "acp_agent", agent });
        return;
      }
      case "update_acp_agent": {
        const index = this.acpAgents.findIndex((agent) => agent.id === body.id);
        if (index < 0) {
          this.err(frame.id, "not_found", `no ACP agent \`${body.id}\``, "Reload the list.");
          return;
        }
        const agent = mockAcpAgent(body.agent);
        this.acpAgents = this.acpAgents.map((entry, at) => (at === index ? agent : entry));
        this.acpSpecs.set(agent.id, body.agent);
        this.ok(frame.id, { type: "acp_agent", agent });
        return;
      }
      case "remove_acp_agent":
        this.acpAgents = this.acpAgents.filter((agent) => agent.id !== body.id);
        this.acpSpecs.delete(body.id);
        this.ok(frame.id, { type: "ack" });
        return;
      case "probe_acp_agent": {
        const agent = this.acpAgents.find((entry) => entry.id === body.id);
        if (!agent) {
          this.err(frame.id, "not_found", `no ACP agent \`${body.id}\``, "Reload the list.");
          return;
        }
        this.ok(frame.id, {
          type: "acp_agent_probe",
          probe: {
            id: agent.id,
            installed: false,
            models: [],
            modes: [],
            efforts: [],
            error: "The browser preview cannot start a local process.",
          },
        });
        return;
      }
      case "list_provider_catalog":
        this.ok(frame.id, {
          type: "provider_catalog",
          providers: mockProviderCatalog(this.acpAgents),
        });
        return;
      case "list_acp_registry":
        this.ok(frame.id, { type: "acp_registry", agents: mockRegistryAgents(this.acpAgents) });
        return;
      case "plan_acp_registry_install": {
        const plan = mockRegistryPlan(body.registry_id, this.acpAgents);
        if (!plan) {
          this.err(
            frame.id,
            "not_found",
            `the ACP registry has no agent \`${body.registry_id}\``,
            null,
          );
          return;
        }
        this.ok(frame.id, { type: "acp_registry_plan", plan });
        return;
      }
      case "install_acp_registry_agent": {
        const plan = mockRegistryPlan(body.confirmation, this.acpAgents);
        if (!plan) {
          this.err(
            frame.id,
            "conflict",
            "this install is no longer waiting to be confirmed",
            "Open the agent again, check what it installs, and confirm that.",
          );
          return;
        }
        const saved = plan.agent.installed_as
          ? this.acpSpecs.get(plan.agent.installed_as)
          : undefined;
        const spec: AcpAgentSpec = {
          id: plan.instance_id,
          name: saved?.name ?? plan.agent.name,
          command: plan.program,
          args: plan.args,
          env: saved?.env ?? {},
          working_dir: saved?.working_dir ?? { kind: "thread_workspace" },
        };
        const agent: AcpAgent = {
          ...mockAcpAgent(spec),
          installed: true,
          registry_id: plan.agent.id,
        };
        this.acpAgents = [...this.acpAgents.filter((entry) => entry.id !== agent.id), agent];
        this.acpSpecs.set(agent.id, spec);
        this.ok(frame.id, { type: "acp_agent", agent });
        return;
      }
      case "list_worktrees":
        this.ok(frame.id, { type: "worktrees", worktrees: this.worktrees });
        return;
      case "list_schedules":
        this.ok(frame.id, { type: "schedules", tasks: [] });
        return;
      case "get_worktree_settings":
        this.ok(frame.id, { type: "worktree_settings", settings: this.worktreeSettings });
        return;
      case "get_worktree_cleanup":
        this.ok(frame.id, {
          type: "worktree_cleanup",
          report: mockCleanupReport(this.worktreeSettings.cleanup?.after_days != null),
        });
        return;
      case "set_worktree_settings":
        this.worktreeSettings = body.settings;
        this.ok(frame.id, { type: "worktree_settings", settings: this.worktreeSettings });
        return;
      case "clear_worktrees": {
        const { removed, skipped } = clearMockWorktrees(
          this.worktrees,
          body.paths ?? null,
          body.force,
          body.bulk,
        );
        this.worktrees = this.worktrees.filter((entry) => !removed.includes(entry.path));
        this.ok(frame.id, {
          type: "worktrees_cleared",
          removed,
          skipped,
          worktrees: this.worktrees,
        });
        return;
      }
      case "list_proxy_profiles":
        this.ok(frame.id, { type: "proxy_profiles", profiles: this.proxyProfiles });
        return;
      case "add_proxy_profile": {
        const drafts =
          body.profile.access_keys.length > 0
            ? body.profile.access_keys
            : body.profile.api_key
              ? [{ label: "Default", key: body.profile.api_key }]
              : [];
        const access_keys = drafts.map((draft, index) => ({
          id: `k${index}`,
          label: draft.label,
          has_secret: true,
        }));
        const profile: ProxyProfile = {
          id: `prx_${this.proxyProfiles.length + 1}`,
          name: body.profile.name,
          base_url: body.profile.base_url,
          default: body.profile.default || this.proxyProfiles.length === 0,
          has_management_key: Boolean(body.profile.management_key),
          has_api_key: access_keys.length > 0,
          access_keys,
          harnesses: [],
          capabilities: null,
        };
        this.proxyProfiles = [...this.proxyProfiles, profile];
        const first = access_keys[0]?.id ?? null;
        this.proxyCatalogs.set(
          mockCatalogKey(profile.id, first),
          mockProxyCatalog(profile.id, first),
        );
        this.ok(frame.id, { type: "proxy_profile", profile });
        return;
      }
      case "update_proxy_profile": {
        const profile = this.proxyProfiles.find((candidate) => candidate.id === body.profile_id);
        if (!profile) {
          this.err(frame.id, "not_found", "That profile is gone.", "Reload profiles.");
          return;
        }
        const patch: ProxyProfilePatch = body.patch;
        const removed = new Set(patch.remove_access_keys);
        const keys = profile.access_keys ?? [];
        const first = keys[0];
        if (patch.clear_api_key && !patch.api_key && first) removed.add(first.id);
        let access_keys = keys
          .filter((key) => !removed.has(key.id))
          .map((key) => {
            const update = patch.update_access_keys.find((candidate) => candidate.id === key.id);
            if (!update) return key;
            return {
              ...key,
              label: update.label ?? key.label,
              has_secret: update.key ? true : (key.has_secret ?? null),
            };
          });
        let next_key = Math.max(-1, ...keys.map((key) => Number(key.id.slice(1)))) + 1;
        const added = [
          ...(patch.api_key && access_keys.length === 0 ? [{ label: "Default" }] : []),
          ...patch.add_access_keys,
        ];
        for (const draft of added) {
          access_keys = [
            ...access_keys,
            { id: `k${next_key}`, label: draft.label, has_secret: true },
          ];
          next_key += 1;
        }
        const labels = access_keys.map((key) => key.label.toLowerCase());
        if (new Set(labels).size !== labels.length) {
          this.err(
            frame.id,
            "invalid_request",
            "this profile already has an access key with that label",
            "Give each access key its own label",
          );
          return;
        }
        const next: ProxyProfile = {
          ...profile,
          name: patch.name ?? profile.name,
          base_url: patch.base_url ?? profile.base_url,
          default: patch.default ?? profile.default,
          has_management_key: patch.clear_management_key
            ? false
            : patch.management_key !== null
              ? true
              : profile.has_management_key,
          has_api_key: access_keys.length > 0,
          access_keys,
          harnesses: profile.harnesses.map((override) =>
            override.access_key && removed.has(override.access_key)
              ? { ...override, access_key: null }
              : override,
          ),
        };
        this.proxyProfiles = this.proxyProfiles.map((candidate) =>
          candidate.id === profile.id ? next : candidate,
        );
        this.ok(frame.id, { type: "proxy_profile", profile: next });
        return;
      }
      case "remove_proxy_profile": {
        this.proxyProfiles = this.proxyProfiles.filter((profile) => profile.id !== body.profile_id);
        for (const key of [...this.proxyCatalogs.keys()]) {
          if (key === body.profile_id || key.startsWith(`${body.profile_id}#`)) {
            this.proxyCatalogs.delete(key);
          }
        }
        this.ok(frame.id, { type: "proxy_profiles", profiles: this.proxyProfiles });
        return;
      }
      case "test_proxy_profile": {
        const report = mockProxyReport();
        this.proxyProfiles = this.proxyProfiles.map((profile) =>
          profile.id === body.profile_id
            ? { ...profile, capabilities: report.capabilities }
            : profile,
        );
        this.ok(frame.id, { type: "proxy_tested", report });
        return;
      }
      case "list_proxy_models": {
        const profile = this.proxyProfiles.find((candidate) => candidate.id === body.profile_id);
        const accessKey =
          profile?.access_keys?.find((key) => key.id === body.access_key)?.id ??
          profile?.access_keys?.[0]?.id ??
          null;
        const id = mockCatalogKey(body.profile_id, accessKey);
        const catalog = this.proxyCatalogs.get(id) ?? mockProxyCatalog(body.profile_id, accessKey);
        this.proxyCatalogs.set(id, catalog);
        this.ok(frame.id, { type: "proxy_models", catalog });
        return;
      }
      case "set_proxy_harness_override": {
        const current = this.proxyProfiles.find((profile) => profile.id === body.profile_id);
        if (!current) {
          this.err(frame.id, "not_found", "That profile is gone.", "Reload profiles.");
          return;
        }
        if (
          body.access_key &&
          !(current.access_keys ?? []).some((key) => key.id === body.access_key)
        ) {
          this.err(
            frame.id,
            "invalid_request",
            `this profile has no access key \`${body.access_key}\``,
            "Refresh the profile list, then choose an existing key",
          );
          return;
        }
        const existing = current.harnesses.find((override) => override.harness === body.harness);
        const override = mockHarnessRow(
          body.harness,
          body.enabled,
          existing?.verified ?? false,
          existing?.note ?? null,
          current.base_url,
          body.access_key ?? existing?.access_key ?? null,
        );
        const next: ProxyProfile = {
          ...current,
          harnesses: existing
            ? current.harnesses.map((candidate) =>
                candidate.harness === body.harness ? override : candidate,
              )
            : [...current.harnesses, override],
        };
        this.proxyProfiles = this.proxyProfiles.map((profile) =>
          profile.id === current.id ? next : profile,
        );
        this.ok(frame.id, { type: "proxy_profile", profile: next });
        return;
      }
      case "apply_proxy_overrides": {
        const profile = this.proxyProfiles.find((candidate) => candidate.id === body.profile_id);
        const routed = new Set(
          (profile?.harnesses ?? []).filter((row) => row.enabled).map((row) => row.harness),
        );
        const live = [...this.threads.values()].filter(
          (thread) => routed.has(thread.summary.harness) && thread.summary.tab === "working",
        );
        this.ok(frame.id, {
          type: "proxy_applied",
          restarted: live.map((thread) => thread.summary.thread_id),
          interrupted: live.map((thread) => thread.summary.thread_id),
        });
        return;
      }
      case "list_proxy_limits": {
        const profile = this.proxyProfiles.find((candidate) => candidate.id === body.profile_id);
        const limits = {
          profile_id: body.profile_id,
          available: Boolean(profile?.has_management_key),
          credentials: profile?.has_management_key
            ? [
                {
                  auth_index: "0",
                  name: "anthropic-work.json",
                  provider: "anthropic",
                  status: "ready",
                  disabled: false,
                  success: 1_284n,
                  failed: 3n,
                  supports_quota: true,
                  cooldowns: [],
                },
                {
                  auth_index: "1",
                  name: "openai-team.json",
                  provider: "openai",
                  status: "cooling down",
                  disabled: false,
                  success: 402n,
                  failed: 18n,
                  supports_quota: true,
                  cooldowns: [
                    {
                      scope: "model",
                      model_key: "mock-codex-a",
                      reason: "429 rate limit",
                      retry_at: iso(8 * 60_000),
                      remaining_seconds: 480n,
                      backoff_level: 2,
                      http_status: 429,
                    },
                  ],
                },
              ]
            : [],
          observed_at: iso(),
          note: profile?.has_management_key
            ? null
            : "Add the management key to read credential health.",
        };
        this.ok(frame.id, { type: "proxy_limits", limits });
        return;
      }
      case "pick_proxy_failover": {
        const profile = this.proxyProfiles.find((candidate) => candidate.id === body.profile_id);
        if (!profile) {
          this.err(frame.id, "not_found", "That profile is gone.", "Reload profiles.");
          return;
        }
        if (
          body.access_key &&
          !(profile.access_keys ?? []).some((key) => key.id === body.access_key)
        ) {
          this.err(
            frame.id,
            "invalid_request",
            `this profile has no access key \`${body.access_key}\``,
            "Refresh the profile list, then choose an existing key",
          );
          return;
        }
        // Candidates come from the catalogue of the key being failed over.
        const accessKey = body.access_key ?? (profile.access_keys ?? [])[0]?.id ?? null;
        const models =
          this.proxyCatalogs.get(mockCatalogKey(profile.id, accessKey))?.models ??
          mockProxyCatalog(profile.id, accessKey).models;
        const family = body.current_model.includes("claude") ? "claude" : "codex";
        const next =
          models.find((model) => model.id !== body.current_model && model.id.includes(family)) ??
          models.find((model) => model.id !== body.current_model);
        this.ok(frame.id, {
          type: "proxy_failover",
          choice: {
            model: next?.id ?? body.current_model,
            account: "anthropic-work.json",
            account_label: "anthropic-work",
            reason: "Same family, lowest cooldown backoff",
          },
        });
        return;
      }
      default: {
        const forgeHandled = this.forge.handle(body, {
          ok: (response) => this.ok(frame.id, response),
          err: (code, message, hint) => this.err(frame.id, code, message, hint),
          later: (ms, fn) => this.later(ms, fn),
          transient: (event) => this.sendTransient(event),
          threadTitle: (threadId) => this.threads.get(threadId)?.summary.title ?? null,
        });
        if (forgeHandled) return;
        const handled = this.fs.handle(body, {
          ok: (response) => this.ok(frame.id, response),
          err: (code, message, hint) => this.err(frame.id, code, message, hint),
          later: (ms, fn) => this.later(ms, fn),
          transient: (event) => this.sendTransient(event),
        });
        if (handled) return;
        this.err(
          frame.id,
          "unsupported",
          `The mock daemon does not implement \`${body.type}\`.`,
          "Phase 2 exercises threads, approvals, the IDE and attachments.",
        );
      }
    }
  }

  // -------------------------------------------------------------------------
  // MCP
  // -------------------------------------------------------------------------

  private mcpSyncConflicts: McpSyncConflict[] = [
    {
      id: "name_srv_sentry",
      server: "sentry",
      kind: "same_name",
      mine: { type: "http", url: "http://127.0.0.1:8933/mcp", header_keys: [] },
      theirs: { type: "http", url: "https://mcp.sentry.test/mcp", header_keys: ["Authorization"] },
      at: iso(-HOUR),
    },
  ];

  /** This computer waits to be confirmed for MCP secrets (ADR-136). */
  private mcpNewComputer = false;

  /** Computers asking for this one's MCP secrets, or that confirmed it (ADR-136). */
  private mcpSyncAsks: McpSyncMachine[] = [
    {
      device_id: "dev_mock_studio",
      name: "studio-mini",
      fingerprint: "7C1E 40A9 D35B 8F02 6E7D",
      ask: "send",
      key_changed: false,
    },
  ];

  /** Writes one demo server, keeping `existing`'s id, and starts it. */
  private putMcpServer(input: McpServerInput, existing: McpServerView | undefined): McpServerView {
    const view: McpServerView = {
      id: existing?.id ?? `srv_${input.name.replace(/[^a-z0-9]+/gi, "_")}`,
      name: input.name,
      transport: transportView(input.transport),
      tags: input.tags,
      enabled: input.enabled,
      status: "starting",
      tool_count: existing?.tool_count ?? 0,
      last_error: null,
      runs_on: null,
      shared_to: existing?.shared_to ?? [],
      imported_from: existing?.imported_from ?? "user",
      updated_at: iso(),
      apps_enabled: existing?.apps_enabled ?? true,
    };
    this.mcpServers = [
      ...this.mcpServers.filter(
        (server) => server.name !== input.name && server.id !== existing?.id,
      ),
      view,
    ].sort((left, right) => left.name.localeCompare(right.name));
    const tools = this.mcpTools[input.name] ?? [];
    this.later(450, () => {
      if (this.disposed) return;
      const index = this.mcpServers.findIndex((server) => server.name === input.name);
      if (index < 0) return;
      const current = this.mcpServers[index];
      if (!current) return;
      this.mcpServers[index] = {
        ...current,
        status: "ready",
        tool_count: tools.length,
        last_error: null,
      };
      this.emitGlobal({
        type: "mcp_server_status",
        server: input.name,
        status: "ready",
        tool_count: tools.length,
        message: null,
        at: iso(),
      });
    });
    return view;
  }

  private mcpSyncStatus(): McpSyncStatus {
    const accepting = this.mcpSyncAsks.some((ask) => ask.ask === "accept");
    return {
      state: "synced",
      last_sync: iso(-120_000),
      message: null,
      waiting: this.mcpServers.filter((server) => server.sync?.waiting).length,
      conflicts: this.mcpSyncConflicts,
      fingerprint: "3F2A 91C0 7BDE 1144 09AF",
      awaiting_confirmation: this.mcpNewComputer,
      // The synced server from orion waits on orion: accepted here, it is
      // offline; not accepted yet, accepting it here is what helps (ADR-136).
      waiting_on: this.mcpNewComputer || accepting ? [] : ["orion"],
      accept_here: accepting ? ["orion"] : [],
      confirm_on: [],
      confirm: this.mcpSyncAsks,
    };
  }

  private sortedMcp(): McpServerView[] {
    return this.mcpViews().sort((left, right) => left.name.localeCompare(right.name));
  }

  /**
   * The servers as the page sees them: a waiting one says what its revision
   * waits on (orion holds it), like the daemon (review round 8).
   */
  private mcpViews(): McpServerView[] {
    const accepting = this.mcpSyncAsks.some((ask) => ask.ask === "accept");
    const wait = {
      accept_here: accepting ? ["orion"] : [],
      confirm_on: this.mcpNewComputer && !accepting ? ["orion"] : [],
      waiting_on: this.mcpNewComputer || accepting ? [] : ["orion"],
    };
    return this.mcpServers.map((server) =>
      server.sync?.waiting ? { ...server, sync: { ...server.sync, wait } } : server,
    );
  }

  // -------------------------------------------------------------------------
  // Network access
  // -------------------------------------------------------------------------

  private networkAddresses(): string[] {
    if (!this.networkAccess.enabled) return [];
    return ["192.168.1.24:47810", "100.101.7.42:47810"];
  }

  private networkSnapshot(): ResponseBody {
    return {
      type: "network_access",
      enabled: this.networkAccess.enabled,
      listening: this.networkAccess.enabled,
      port: NETWORK_PORT,
      addresses: this.networkAddresses(),
      error: null,
    };
  }

  private handleMcp(id: number, request: McpRequest): void {
    const appRequest =
      request.type === "read_app_document" ||
      request.type === "get_app_tool" ||
      request.type === "call_app_tool" ||
      request.type === "read_app_resource";
    const charts = this.mcpServers.find((entry) => entry.name === DEMO_APP_SERVER);
    if (appRequest && !charts) {
      // As a daemon answers once the app's server was removed (ADR-149).
      this.err(
        id,
        "conflict",
        `"${DEMO_APP_SERVER}" is not the server that showed this app any more`,
        "Run the tool again to show its app",
      );
      return;
    }
    if (appRequest && charts?.apps_enabled === false) {
      // As a daemon answers for a server whose apps are off (ADR-149).
      this.err(id, "conflict", `MCP Apps are off for "${DEMO_APP_SERVER}" on this computer`, null);
      return;
    }
    try {
      const app = demoAppResponse(request);
      if (app) {
        this.ok(id, app);
        return;
      }
    } catch (error) {
      this.err(id, "invalid_request", error instanceof Error ? error.message : String(error), null);
      return;
    }
    if (request.type === "set_apps_enabled") {
      const server = this.mcpServers.find((entry) => entry.name === request.name);
      if (!server) {
        this.err(id, "not_found", `no MCP server named "${request.name}" is configured`, null);
        return;
      }
      server.apps_enabled = request.enabled;
      this.ok(id, { type: "mcp_server", server });
      this.sendTransient({
        type: "mcp_apps_changed",
        server: server.name,
        // The identity the demo's app was journaled with (ADR-149).
        server_id: (server.name === DEMO_APP_SERVER ? DEMO_APP.server_id : null) ?? server.id,
        enabled: request.enabled,
      });
      return;
    }
    switch (request.type) {
      case "list_servers": {
        this.ok(id, { type: "mcp_servers", servers: this.sortedMcp() });
        return;
      }
      case "sync_status": {
        this.ok(id, { type: "mcp_sync_status", status: this.mcpSyncStatus() });
        return;
      }
      case "confirm_sync_machine": {
        this.mcpSyncAsks = this.mcpSyncAsks.filter((ask) => ask.device_id !== request.device_id);
        this.ok(id, { type: "mcp_sync_status", status: this.mcpSyncStatus() });
        return;
      }
      case "resolve_sync": {
        this.mcpSyncConflicts = this.mcpSyncConflicts.filter(
          (conflict) => conflict.id !== request.conflict_id,
        );
        this.ok(id, { type: "mcp_sync_status", status: this.mcpSyncStatus() });
        return;
      }
      case "upsert": {
        const existing = this.mcpServers.find((server) => server.name === request.input.name);
        this.ok(id, { type: "mcp_server", server: this.putMcpServer(request.input, existing) });
        return;
      }
      case "create": {
        const name = request.input.name.trim().toLowerCase();
        if (this.mcpServers.some((server) => server.name === name)) {
          this.err(id, "conflict", `An MCP server named "${name}" already exists.`, null);
          return;
        }
        const server = this.putMcpServer({ ...request.input, name }, undefined);
        this.ok(id, { type: "mcp_server", server });
        return;
      }
      case "update": {
        const existing = this.mcpServers.find((server) => server.id === request.id);
        if (!existing) {
          this.err(id, "not_found", `${request.expected.name} is not configured.`, null);
          return;
        }
        if (
          existing.name !== request.expected.name ||
          JSON.stringify(existing.transport) !== JSON.stringify(request.expected.transport)
        ) {
          this.err(id, "conflict", `"${existing.name}" was changed somewhere else.`, null);
          return;
        }
        const name = request.patch.name?.trim().toLowerCase() ?? existing.name;
        if (this.mcpServers.some((server) => server.name === name && server.id !== existing.id)) {
          this.err(id, "conflict", `An MCP server named "${name}" already exists.`, null);
          return;
        }
        const transport = request.patch.transport ?? inputOf(existing.transport);
        const server = this.putMcpServer(
          { name, transport, tags: existing.tags, enabled: existing.enabled },
          existing,
        );
        this.ok(id, { type: "mcp_server", server });
        return;
      }
      case "remove": {
        const before = this.mcpServers.length;
        this.mcpServers = this.mcpServers.filter((server) => server.name !== request.name);
        if (this.mcpServers.length === before) {
          this.err(id, "not_found", `${request.name} is not configured.`, "The list is current.");
          return;
        }
        this.ok(id, { type: "ack" });
        return;
      }
      case "sign_in": {
        const issuer = "auth.linear.test";
        this.ok(id, {
          type: "mcp_sign_in",
          sign_in: {
            server: request.name,
            authorization_url: `https://${issuer}/authorize?client_id=rein&state=demo`,
            host: issuer,
            redirect_uri: "http://127.0.0.1:41873/callback",
            expires_at: iso(10 * 60_000),
          },
        });
        return;
      }
      case "finish_sign_in":
      case "sign_out": {
        const signedIn = request.type === "finish_sign_in";
        if (signedIn && !request.address.includes("state=demo")) {
          this.err(
            id,
            "invalid_request",
            "that is not the address of the page your browser ended on. Copy all of it",
            null,
          );
          return;
        }
        const server = this.mcpServers.find((entry) => entry.name === request.name);
        if (!server) {
          this.err(id, "not_found", `${request.name} is not configured.`, "Refresh the list.");
          return;
        }
        server.sign_in = signedIn ? "signed_in" : "needed";
        server.status = signedIn ? "ready" : "error";
        server.last_error = signedIn ? null : "it needs you to sign in";
        this.ok(id, { type: "mcp_server", server: { ...server } });
        return;
      }
      case "set_enabled": {
        const index = this.mcpServers.findIndex((server) => server.name === request.name);
        if (index < 0) {
          this.err(id, "not_found", `${request.name} is not configured.`, "Refresh the list.");
          return;
        }
        const current = this.mcpServers[index];
        if (!current) return;
        const enabled = {
          by_harness: [...current.enabled.by_harness],
          by_machine: [...current.enabled.by_machine],
        };
        if (request.harness) {
          enabled.by_harness = enabled.by_harness.filter(
            (entry) => entry.harness !== request.harness,
          );
          enabled.by_harness.push({ harness: request.harness, enabled: request.enabled });
        }
        if (request.machine) {
          enabled.by_machine = enabled.by_machine.filter(
            (entry) => entry.machine !== request.machine,
          );
          enabled.by_machine.push({ machine: request.machine, enabled: request.enabled });
        }
        const next = { ...current, enabled, updated_at: iso() };
        this.mcpServers[index] = next;
        this.ok(id, { type: "mcp_server", server: next });
        return;
      }
      case "import": {
        this.ok(id, {
          type: "mcp_import_preview",
          preview: buildMcpImportPreview(this.mcpServers, request.harness),
        });
        return;
      }
      case "apply_import": {
        const preview = buildMcpImportPreview(this.mcpServers, request.harness);
        const added: McpServerView[] = [];
        for (const candidate of preview.candidates) {
          if (candidate.existing) continue;
          if (request.names && !request.names.includes(candidate.name)) continue;
          if (this.mcpServers.some((server) => server.name === candidate.name)) continue;
          const server: McpServerView = {
            id: `srv_${candidate.name.replace(/[^a-z0-9]+/gi, "_")}`,
            name: candidate.name,
            transport: candidate.transport,
            tags: ["imported"],
            enabled: { by_harness: [], by_machine: [] },
            status: "stopped",
            tool_count: 0,
            last_error: null,
            runs_on: null,
            shared_to: [],
            imported_from: request.harness,
            updated_at: iso(),
            apps_enabled: true,
          };
          this.mcpServers.push(server);
          added.push(server);
        }
        this.mcpServers.sort((left, right) => left.name.localeCompare(right.name));
        // Like the daemon, the reply lists only what this import added.
        this.ok(id, { type: "mcp_servers", servers: added });
        return;
      }
      case "resolve_conflict": {
        const index = this.mcpServers.findIndex((server) => server.name === request.name);
        if (index < 0) {
          this.err(id, "not_found", `${request.name} is not configured.`, "Refresh the list.");
          return;
        }
        const current = this.mcpServers[index];
        if (!current) return;
        const preview = buildMcpImportPreview(this.mcpServers, request.harness);
        const conflict = preview.conflicts.find((entry) => entry.name === request.name);
        let next = { ...current, last_error: null, updated_at: iso() };
        if (request.resolution.action === "use_theirs" && conflict) {
          next = { ...next, transport: conflict.incoming, status: "starting" };
        } else if (request.resolution.action === "rename" && conflict) {
          const name = request.resolution.name.trim();
          if (name) {
            this.mcpServers.push({
              ...next,
              id: `srv_${name.replace(/[^a-z0-9]+/gi, "_")}`,
              name,
              transport: conflict.incoming,
              imported_from: request.harness,
            });
          }
        }
        this.mcpServers[index] = next;
        this.mcpServers.sort((left, right) => left.name.localeCompare(right.name));
        this.ok(id, { type: "mcp_server", server: next });
        return;
      }
      case "share": {
        const index = this.mcpServers.findIndex((server) => server.name === request.name);
        if (index < 0) {
          this.err(id, "not_found", `${request.name} is not configured.`, "Refresh the list.");
          return;
        }
        const current = this.mcpServers[index];
        if (!current) return;
        const shared_to = Array.from(new Set([...current.shared_to, request.to_machine]));
        const next = { ...current, shared_to };
        this.mcpServers[index] = next;
        this.ok(id, { type: "mcp_server", server: next });
        return;
      }
      case "unshare": {
        const index = this.mcpServers.findIndex((server) => server.name === request.name);
        if (index < 0) {
          this.err(id, "not_found", `${request.name} is not configured.`, "Refresh the list.");
          return;
        }
        const current = this.mcpServers[index];
        if (!current) return;
        this.mcpServers[index] = {
          ...current,
          shared_to: current.shared_to.filter((machine) => machine !== request.machine),
        };
        this.ok(id, { type: "ack" });
        return;
      }
      case "outside_agent_settings":
      case "set_outside_agent_settings_enabled": {
        if (request.type === "set_outside_agent_settings_enabled") {
          this.outsideAgents = request.enabled;
        }
        this.ok(id, { type: "outside_agent_settings", settings: { enabled: this.outsideAgents } });
        return;
      }
      case "list_outside_agents": {
        this.ok(id, { type: "outside_agents", agents: [], mcp_url: "http://127.0.0.1:8797/mcp" });
        return;
      }
      case "list_outside_agent_sign_ins": {
        this.ok(id, { type: "outside_agent_sign_ins", sign_ins: [] });
        return;
      }
      case "agent_tools": {
        this.ok(id, { type: "agent_tools", settings: this.agentTools });
        return;
      }
      case "set_agent_tools_enabled": {
        const { harness, enabled } = request;
        const matrix = this.agentTools.enabled;
        this.agentTools = {
          ...this.agentTools,
          enabled: {
            ...matrix,
            by_harness: [
              ...matrix.by_harness.filter((entry) => entry.harness !== harness),
              { harness, enabled },
            ],
          },
        };
        this.ok(id, { type: "agent_tools", settings: this.agentTools });
        return;
      }
      case "set_agent_capability": {
        this.agentTools = { ...this.agentTools, [request.capability]: request.enabled };
        this.ok(id, { type: "agent_tools", settings: this.agentTools });
        return;
      }
      case "set_council_settings": {
        const { enabled, threshold, reviewers } = request.settings;
        if (enabled && !request.opt_in && !this.agentTools.council?.enabled) {
          this.err(
            id,
            "invalid_request",
            "Council review was turned off elsewhere.",
            "Cancel this edit and turn it on again to enable it.",
          );
          return;
        }
        const seats = new Set(reviewers.map((reviewer) => JSON.stringify(reviewer)));
        if (
          enabled &&
          (!Number.isInteger(threshold) ||
            threshold < 1 ||
            threshold > 10 ||
            reviewers.length < 1 ||
            reviewers.length > 8 ||
            seats.size !== reviewers.length)
        ) {
          this.err(
            id,
            "invalid_request",
            "The council needs 1 to 8 different reviewers and a passing score from 1 to 10.",
            "Change the panel and save again.",
          );
          return;
        }
        this.agentTools = { ...this.agentTools, council: request.settings };
        this.ok(id, { type: "agent_tools", settings: this.agentTools });
        return;
      }
      case "pending_approvals": {
        // No shared calls wait on this machine in the demo.
        this.ok(id, { type: "mcp_approvals", approvals: [] });
        return;
      }
      case "list_tools": {
        const tools = this.mcpTools[request.name] ?? [];
        this.ok(id, { type: "mcp_tools", server: request.name, tools });
        return;
      }
      case "test_call": {
        const isError = request.tool === "fail";
        const duration = 18 + Math.floor(Math.random() * 40);
        const result: McpTestCallResult = {
          content: isError
            ? "The tool reported an error: permission denied."
            : JSON.stringify(
                { ok: true, tool: request.tool, arguments: request.arguments },
                null,
                2,
              ),
          is_error: isError,
          truncated: false,
          duration_ms: duration as unknown as bigint,
        };
        this.ok(id, { type: "mcp_call", result });
        this.later(80, () => {
          if (this.disposed) return;
          this.emitGlobal({
            type: "mcp_tool_called",
            server: request.name,
            tool: request.tool,
            qualified_name: `${request.name}__${request.tool}`,
            caller: { kind: "client" },
            ok: !isError,
            duration_ms: duration as unknown as bigint,
            error: isError ? "permission denied" : null,
            at: iso(),
          });
        });
        return;
      }
      default: {
        this.err(
          id,
          "unsupported",
          `The mock daemon does not implement MCP \`${(request as { type: string }).type}\`.`,
          "Use the list, upsert, toggle, import, share or call actions.",
        );
      }
    }
  }

  // -------------------------------------------------------------------------
  // Skills
  // -------------------------------------------------------------------------

  private handleSkills(id: number, request: SkillsBody): void {
    switch (request.type) {
      case "skills_list": {
        this.ok(id, { type: "skills", inventory: this.skillInventory });
        if (!this.syncEmitted) {
          this.syncEmitted = true;
          this.later(140, () => {
            if (this.disposed) return;
            this.emitGlobal({ type: "sync_status", ...mockSyncStatus() });
          });
        }
        return;
      }
      case "skills_add": {
        const source = request.source;
        const haystack =
          source.type === "local_folder"
            ? source.path
            : source.type === "git"
              ? `${source.url}${source.subdir ?? ""}`
              : source.type === "harness_dir"
                ? source.path
                : (request.name ?? "");
        if (/secret|credential/i.test(`${request.name ?? ""}${haystack}`)) {
          this.err(
            id,
            "invalid_request",
            "This skill contains what looks like a credential.",
            "Remove the secret from every file and add the skill again. rein will not install it.",
          );
          return;
        }
        const fallback =
          source.type === "local_folder"
            ? (source.path.split("/").filter(Boolean).at(-1) ?? "skill")
            : source.type === "git"
              ? (source.subdir?.split("/").filter(Boolean).at(-1) ??
                source.url
                  .split("/")
                  .filter(Boolean)
                  .at(-1)
                  ?.replace(/\.git$/, "") ??
                "skill")
              : "skill";
        const name = (request.name?.trim() || fallback).replace(/[^a-z0-9-]+/gi, "-");
        if (this.skillInventory.skills.some((skill) => skill.name === name)) {
          this.err(
            id,
            "conflict",
            `${name} already exists at a different version.`,
            "Open Skills → Conflicts to settle the two versions.",
          );
          return;
        }
        const skill = skillFromSource(source, name, request.harnesses);
        this.skillInventory = {
          ...this.skillInventory,
          skills: [...this.skillInventory.skills, skill].sort((left, right) =>
            left.name.localeCompare(right.name),
          ),
        };
        this.ok(id, { type: "skill_added", skill });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_update": {
        const index = this.skillInventory.skills.findIndex(
          (skill) => skill.id === request.skill_id,
        );
        const current = this.skillInventory.skills[index];
        if (!current) {
          this.err(id, "not_found", "That skill is not in the registry.", "Refresh the list.");
          return;
        }
        const skill = skillFromSource(request.source, current.name, MOCK_HARNESSES);
        const next = {
          ...skill,
          id: current.id,
          description: current.description,
          total_bytes: current.total_bytes,
        };
        const skills = [...this.skillInventory.skills];
        skills[index] = next;
        this.skillInventory = { ...this.skillInventory, skills };
        this.ok(id, { type: "skill_added", skill: next });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_remove": {
        this.skillInventory = {
          ...this.skillInventory,
          skills: this.skillInventory.skills.filter((skill) => skill.id !== request.skill_id),
        };
        this.skillConflicts = this.skillConflicts.filter(
          (conflict) => conflict.skill_id !== request.skill_id,
        );
        this.ok(id, { type: "ack" });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_set_enabled": {
        const index = this.skillInventory.skills.findIndex(
          (skill) => skill.id === request.skill_id,
        );
        const current = this.skillInventory.skills[index];
        if (!current) {
          this.err(id, "not_found", "That skill is not in the registry.", "Refresh the list.");
          return;
        }
        const installs = current.installs.map((entry) =>
          entry.harness === request.harness
            ? {
                ...install(current.name, entry.harness, request.enabled ? current.version : null, {
                  missing: !request.enabled,
                }),
                enabled: request.enabled,
              }
            : entry,
        );
        const skill = { ...current, installs };
        const skills = [...this.skillInventory.skills];
        skills[index] = skill;
        this.skillInventory = { ...this.skillInventory, skills };
        this.ok(id, { type: "skill_added", skill });
        return;
      }
      case "skills_import_preview": {
        const preview = buildSkillImportPreview(
          new Set(this.skillInventory.skills.map((skill) => skill.name)),
          this.adoptedSkillPaths,
        );
        this.skillPreview = preview;
        this.ok(id, { type: "skills_import_preview", preview });
        return;
      }
      case "skills_import_commit": {
        const preview = this.skillPreview ?? buildSkillImportPreview();
        const ids = new Set(request.candidate_ids);
        for (const candidate of preview.candidates) {
          if (!ids.has(candidate.id) || candidate.conflict) continue;
          if (request.manage) this.adoptedSkillPaths.add(candidate.source_path);
          if (candidate.duplicate) continue;
          if (this.skillInventory.skills.some((skill) => skill.name === candidate.name)) continue;
          const skill = skillFromSource(
            { type: "harness_dir", harness: candidate.harness, path: candidate.source_path },
            candidate.name,
            [candidate.harness],
          );
          skill.version = candidate.version;
          skill.description = candidate.description;
          // The copies hold the scanned version too, so the row shows no drift.
          skill.installs = skill.installs.map((entry) =>
            entry.version ? { ...entry, version: candidate.version } : entry,
          );
          this.skillInventory = {
            ...this.skillInventory,
            skills: [...this.skillInventory.skills, skill].sort((left, right) =>
              left.name.localeCompare(right.name),
            ),
          };
        }
        this.ok(id, { type: "ack" });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_conflicts": {
        this.ok(id, { type: "skill_conflicts", conflicts: this.skillConflicts });
        return;
      }
      case "skills_resolve_conflict": {
        const conflict = this.skillConflicts.find((entry) => entry.id === request.conflict_id);
        if (conflict) {
          if (request.resolution === "keep_remote" && conflict.skill_id) {
            this.skillInventory = {
              ...this.skillInventory,
              skills: this.skillInventory.skills.map((skill) =>
                skill.id === conflict.skill_id
                  ? { ...skill, version: conflict.remote_version }
                  : skill,
              ),
            };
          }
          this.skillConflicts = this.skillConflicts.filter(
            (entry) => entry.id !== request.conflict_id,
          );
        }
        this.ok(id, { type: "ack" });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_managed_preview": {
        const preview = buildSkillImportPreview(
          new Set(this.skillInventory.skills.map((skill) => skill.name)),
          this.adoptedSkillPaths,
        );
        this.skillPreview = preview;
        const foreign: SkillForeignEntry[] = preview.candidates
          .filter((candidate) => !candidate.managed)
          .map((candidate) => ({
            id: candidate.id,
            name: candidate.name,
            description: candidate.description,
            version: candidate.version,
            path: candidate.source_path,
            harnesses: [candidate.harness],
            link: false,
            kind: candidate.conflict ? "conflict" : candidate.duplicate ? "in_registry" : "new",
            in_place: candidate.duplicate,
            clash: false,
          }));
        this.ok(id, { type: "skills_managed_preview", preview: { foreign } });
        return;
      }
      case "skills_set_managed": {
        const preview = this.skillPreview ?? buildSkillImportPreview();
        const chosen = new Map(request.choices.map((choice) => [choice.id, choice.action]));
        let disabled = this.skillInventory.disabled;
        let skills = this.skillInventory.skills;
        if (request.enabled) {
          for (const candidate of preview.candidates) {
            if (candidate.managed) continue;
            this.adoptedSkillPaths.add(candidate.source_path);
            // Without a valid choice a folder is set aside, as the daemon does.
            const action = chosen.get(candidate.id) ?? "disable";
            if (action === "remove") continue;
            if (action === "keep" && candidate.duplicate) continue;
            if (action === "import" && !candidate.conflict && !candidate.duplicate) {
              const skill = skillFromSource(
                { type: "harness_dir", harness: candidate.harness, path: candidate.source_path },
                candidate.name,
                [candidate.harness],
              );
              skill.version = candidate.version;
              skill.description = candidate.description;
              // The copies hold the scanned version too, so the row shows no drift.
              skill.installs = skill.installs.map((entry) =>
                entry.version ? { ...entry, version: candidate.version } : entry,
              );
              skills = [...skills, skill].sort((left, right) =>
                left.name.localeCompare(right.name),
              );
              continue;
            }
            disabled = [
              ...disabled,
              {
                id: `sd_${candidate.id}`,
                name: candidate.name,
                description: candidate.description,
                harnesses: [candidate.harness],
                original_path: candidate.source_path,
                link: false,
                disabled_at: iso(),
                imported_as: null,
                original_incomplete: false,
              },
            ];
          }
        } else {
          // Brought-in originals stay aside; everything else goes back.
          for (const entry of disabled) {
            if (!entry.imported_as) this.adoptedSkillPaths.delete(entry.original_path);
          }
          disabled = disabled.filter((entry) => entry.imported_as);
        }
        this.skillInventory = {
          ...this.skillInventory,
          skills,
          disabled,
          managed: request.enabled,
        };
        this.ok(id, { type: "skills", inventory: this.skillInventory });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_set_managed_labs": {
        this.skillInventory = {
          ...this.skillInventory,
          managed_labs: request.enabled,
          managed: request.enabled ? this.skillInventory.managed : false,
          disabled: request.enabled
            ? this.skillInventory.disabled
            : this.skillInventory.disabled.filter((entry) => entry.imported_as),
        };
        this.ok(id, { type: "skills", inventory: this.skillInventory });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_disabled_action": {
        const entry = this.skillInventory.disabled.find((item) => item.id === request.entry_id);
        if (!entry) {
          this.err(id, "not_found", "That skill is no longer set aside.", "Refresh the list.");
          return;
        }
        if (request.action === "restore" && this.skillInventory.managed) {
          this.err(
            id,
            "conflict",
            `${entry.name} cannot go back while rein manages the skill folders`,
            "Bring it into rein, or turn off managed skills first",
          );
          return;
        }
        let skills = this.skillInventory.skills;
        if (request.action === "import") {
          const harness = entry.harnesses[0] ?? "claude_code";
          const skill = skillFromSource(
            { type: "harness_dir", harness, path: entry.original_path },
            entry.name,
            entry.harnesses,
          );
          skill.description = entry.description;
          skills = [...skills, skill].sort((left, right) => left.name.localeCompare(right.name));
        }
        if (request.action === "restore") this.adoptedSkillPaths.delete(entry.original_path);
        // Bringing a skill in keeps its original aside until it is deleted.
        const disabled =
          request.action === "import"
            ? this.skillInventory.disabled.map((item) =>
                item.id === entry.id ? { ...item, imported_as: entry.name } : item,
              )
            : this.skillInventory.disabled.filter((item) => item.id !== entry.id);
        this.skillInventory = { ...this.skillInventory, skills, disabled };
        this.ok(id, { type: "skills", inventory: this.skillInventory });
        this.emitGlobal({ type: "skills_changed", host: "atlas", at: iso() });
        return;
      }
      case "skills_set_on": {
        const index = this.skillInventory.skills.findIndex(
          (skill) => skill.id === request.skill_id,
        );
        const current = this.skillInventory.skills[index];
        if (!current) {
          this.err(id, "not_found", "That skill is not in the registry.", "Refresh the list.");
          return;
        }
        const detected = new Set(
          this.skillInventory.harnesses
            .filter((entry) => entry.detected)
            .map((entry) => entry.harness),
        );
        const installs = current.installs.map((entry) => {
          const on = request.on && detected.has(entry.harness);
          return {
            ...install(current.name, entry.harness, on ? current.version : null, { missing: !on }),
            enabled: on,
          };
        });
        const skill = { ...current, installs };
        const skills = [...this.skillInventory.skills];
        skills[index] = skill;
        this.skillInventory = { ...this.skillInventory, skills };
        this.ok(id, { type: "skill_added", skill });
        return;
      }
      case "skills_resolve_duplicate": {
        this.skillInventory = {
          ...this.skillInventory,
          duplicates: this.skillInventory.duplicates.filter(
            (duplicate) => duplicate.name !== request.name,
          ),
        };
        this.ok(id, { type: "skills", inventory: this.skillInventory });
        return;
      }
      case "skills_list_package":
      case "skills_add_package": {
        this.err(
          id,
          "unsupported",
          "The mock daemon does not run the skills CLI.",
          "Add a skill from a folder or git instead.",
        );
        return;
      }
      case "skills_sync_now": {
        this.ok(id, { type: "skill_sync_status", status: mockSyncStatus() });
        return;
      }
      case "skills_diff": {
        const diff: SkillDiff = {
          skill_id: request.skill_id,
          from_version: request.from_version,
          to_version: request.to_version ?? "9b2e4d8",
          files: [
            {
              path: "SKILL.md",
              change: "modified",
              old_blake3: "7c1e",
              new_blake3: "b4a9",
              old_size: 1_840,
              new_size: 2_210,
            },
            {
              path: "references/release-checklist.md",
              change: "added",
              old_blake3: null,
              new_blake3: "0f3d",
              old_size: null,
              new_size: 940,
            },
            {
              path: "assets/old-template.png",
              change: "removed",
              old_blake3: "a8c2",
              new_blake3: null,
              old_size: 18_400,
              new_size: null,
            },
          ],
        };
        this.ok(id, { type: "skill_diff", diff });
        return;
      }
      default: {
        this.err(
          id,
          "unsupported",
          `The mock daemon does not implement \`${(request as { type: string }).type}\`.`,
          "Phase 2 exercises the skill list, toggles, import, sync and diff.",
        );
      }
    }
  }

  private blobInfo(id: string, blob: MockBlob): BlobInfo {
    return {
      id,
      name: blob.name,
      mime: blob.mime,
      size: blob.size,
      created_at: blob.created_at,
      has_thumbnail: blob.mime.startsWith("image/"),
    };
  }

  private mockLimit(threadId: string, turnId: string): void {
    const entry = this.threads.get(threadId);
    if (!entry || this.disposed) return;
    const resetAt = new Date(Date.now() + 90_000).toISOString();
    const status: LimitStatus = {
      thread_id: threadId,
      harness: entry.summary.harness,
      account: "orion",
      provider: "anthropic",
      model: entry.summary.model,
      reset_at: resetAt,
      message: "The provider's short-window budget is exhausted.",
      consumed: 100,
      limit: 100,
      observed_at: iso(),
      source: "harness",
    };
    this.limitHistory = [status, ...this.limitHistory];
    const schedule: ResumeSchedule = {
      schedule_id: `sched_${this.schedules.length + 1}`,
      thread_id: threadId,
      scheduled_at: iso(),
      resume_at: resetAt,
      attempt: 0,
      state: "scheduled",
      reason: "The provider reported a reset time; auto-resume is armed.",
      prompt: this.resumePolicy.prompt,
      mode_ceiling: null,
      failover: this.resumePolicy.failover
        ? {
            model: "mock-claude-a",
            account: "anthropic-work.json",
            account_label: "anthropic-work",
            reason: "Same family, warmer credential",
          }
        : null,
      last_error: null,
    };
    this.schedules = [schedule, ...this.schedules];
    entry.summary = {
      ...entry.summary,
      tab: "working",
      agent_state: "rate_limited",
      needs_attention: false,
      pending_guest_requests: 0,
      resume_at: resetAt,
      limit: {
        harness: entry.summary.harness,
        reset_at: resetAt,
        message: status.message,
      },
      last_activity: iso(),
    };
    this.emit(threadId, {
      type: "usage_limit_hit",
      thread_id: threadId,
      reset_at: resetAt,
      auto_resume: true,
    });
    this.emit(threadId, { type: "thread_upserted", ...entry.summary });
    this.sendUsage({ type: "limit_status", status });
    this.sendUsage({ type: "schedule_changed", schedule });
    this.sendUsage({
      type: "usage_tick",
      thread_id: threadId,
      run_id: turnId,
      usage: usage(1_200, 40, 900, 400),
      ttft_ms: 380,
      tps: null,
      estimated_tokens: 0,
      context_tokens: entry.summary.context_tokens ?? null,
      context_window: entry.summary.context_window,
      elapsed_ms: 900,
      tool_ms: 0,
      at: iso(),
    });
  }

  /** The background read: one pushed report per interval while it is on. */
  private scheduleAccountLimitsPush(): void {
    const generation = ++this.accountLimitsPush;
    const every: Record<AccountLimitsInterval, number | null> = {
      off: null,
      one_minute: 60_000,
      five_minutes: 5 * 60_000,
      fifteen_minutes: 15 * 60_000,
    };
    const ms = every[this.accountLimitsInterval];
    this.accountLimitsPushArmed = ms !== null;
    if (ms === null) return;
    this.later(ms, () => {
      if (generation !== this.accountLimitsPush) return;
      this.sendAccountLimits(this.accountLimitsReport(0));
      this.scheduleAccountLimitsPush();
    });
  }

  private sendAccountLimits(report: AccountLimitsReport): void {
    if (this.disposed) return;
    const frame: ServerFrame = { kind: "account_limits_changed", report };
    this.handlers.onMessage(wire(frame));
  }

  private sendUsage(event: import("@/gen").UsageStreamEvent): void {
    if (this.disposed) return;
    const frame: ServerFrame = { kind: "usage_event", event };
    this.handlers.onMessage(wire(frame));
  }

  private usagePrices(): UsagePrices {
    const models = new Set<string>(Object.keys(this.usagePriceOverrides));
    for (const thread of this.threads.values()) models.add(thread.summary.model);
    for (const model of this.usageHiddenModels) models.add(model);
    const ran = this.ranModels();
    const merged = effectiveModelMerges(this.usageModelMerges, ran);
    for (const model of merged.keys()) models.add(model);
    return {
      overrides: { ...this.usagePriceOverrides },
      models: [...models].sort().map((model) => ({
        model,
        builtin: model.startsWith("claude-sonnet")
          ? {
              input_per_million: 3_000_000,
              output_per_million: 15_000_000,
              cache_read_per_million: 300_000,
              cache_write_per_million: 3_750_000,
            }
          : null,
        // Like the daemon: only a model with turns ran.
        ...(ran.has(trimModelId(model)) ? { ran: true } : {}),
      })),
      editable: true,
      hidden: [...this.usageHiddenModels].sort(),
      merged: Object.fromEntries(merged),
    };
  }

  /** Every model a demo thread ran on, trimmed, as the merge rules match them. */
  private ranModels(): Set<string> {
    return new Set([...this.threads.values()].map((entry) => trimModelId(entry.summary.model)));
  }

  private usageReport(body: Extract<ClientRequest, { type: "get_usage" }>): UsageReport {
    const bucket = body.bucket ?? "day";
    const span = bucket === "hour" ? 60 * 60_000 : 24 * 60 * 60_000;
    const now = Date.now();
    const since = body.range.since ? Date.parse(body.range.since) : now - 14 * span;
    const count = Math.max(1, Math.min(30, Math.ceil((now - since) / span)));
    const lastStart = Math.floor(now / span) * span;
    const starts = Array.from(
      { length: count },
      (_, index) => lastStart - (count - 1 - index) * span,
    );

    const merge = body.merge_models === true;
    const merges = effectiveModelMerges(this.usageModelMerges, this.ranModels());
    const keyOf = (thread: ThreadSummary, grouping: UsageGroupBy): string => {
      switch (grouping) {
        case "harness":
          // The daemon's ledger keys a harness by its slug ("claude-code").
          return thread.harness.replaceAll("_", "-");
        case "model":
          // Merged in the report, like the daemon, only when asked.
          return merge ? (merges.get(trimModelId(thread.model)) ?? thread.model) : thread.model;
        case "machine":
          return thread.host;
        case "workspace":
          return thread.workspace_path;
        case "thread":
          return thread.thread_id;
        default:
          return "all";
      }
    };

    const threads = [...this.threads.values()]
      .map((entry) => entry.summary)
      .filter((thread) => {
        if (body.scope === "thread") return thread.thread_id === body.scope_id;
        if (body.scope === "workspace") return thread.workspace_path === body.scope_id;
        if (body.scope === "machine") return thread.host === body.scope_id;
        return true;
      });

    const seriesGrouping = body.series_group_by ?? body.group_by;
    const seriesTotals = new Map<string, UsageTotals[]>();
    const totals = emptyTotals();
    const groups = new Map<string, UsageTotals>();
    const buckets = starts.map((start) => ({
      start: new Date(start).toISOString(),
      end: new Date(start + span).toISOString(),
      totals: emptyTotals(),
    }));

    threads.forEach((thread, threadIndex) => {
      const threadTotals = totalOf(thread.usage);
      const weights = starts.map((_, index) => 0.4 + ((index * 7 + threadIndex * 13) % 9) / 10);
      const weightSum = weights.reduce((sum, weight) => sum + weight, 0);
      const seriesKey = keyOf(thread, seriesGrouping);
      const keyed = seriesTotals.get(seriesKey) ?? starts.map(() => emptyTotals());
      starts.forEach((_, index) => {
        const ratio = (weights[index] ?? 0) / weightSum;
        const share = scaleTotals(threadTotals, ratio);
        const point = buckets[index];
        if (point) point.totals = addTotals(point.totals, share);
        const keyedPoint = keyed[index];
        if (keyedPoint) keyed[index] = addTotals(keyedPoint, share);
      });
      seriesTotals.set(seriesKey, keyed);

      const groupKey = keyOf(thread, body.group_by);
      groups.set(groupKey, addTotals(groups.get(groupKey) ?? emptyTotals(), threadTotals));
      const added = addTotals(totals, threadTotals);
      Object.assign(totals, added);
    });

    const series: UsageSeries[] = [...seriesTotals.entries()].map(([key, points]) => ({
      key,
      points: points.map((pointTotals, index) => ({
        start: new Date(starts[index] ?? lastStart).toISOString(),
        end: new Date((starts[index] ?? lastStart) + span).toISOString(),
        totals: pointTotals,
      })),
    }));

    const turns = totals.turns;
    const grouped: UsageGroup[] = [...groups.entries()].map(([key, groupTotals]) => ({
      key,
      totals: meanTotals(groupTotals, groupTotals.turns),
    }));

    return {
      scope: body.scope,
      scope_id: body.scope_id,
      range: body.range,
      group_by: body.group_by,
      bucket,
      series_group_by: body.series_group_by,
      totals: meanTotals(totals, turns),
      buckets,
      series,
      groups: grouped,
      ...(merge && merges.size > 0 ? { merged: Object.fromEntries(merges) } : {}),
    };
  }

  private limitsReport(): LimitsReport {
    return { limits: this.limitHistory, policy: this.resumePolicy };
  }

  /**
   * What a daemon with Codex and Claude Code signed in locally and OpenCode
   * routed through a CLIProxyAPI profile would report: every account state
   * the Limits view draws, with reset times relative to now.
   */
  private accountLimitsReport(checkedAgo = 2 * 60_000): AccountLimitsReport {
    const MIN = 60_000;
    // Built at runtime so no address-shaped literal sits in the source.
    const email = (user: string) => [user, "example.com"].join("@");
    const limitWindow = (
      id: string,
      overrides: Partial<LimitWindow> & Pick<LimitWindow, "kind">,
    ): LimitWindow => ({
      id,
      label: null,
      used_percent: null,
      used: null,
      limit: null,
      unit: null,
      window_minutes: null,
      resets_at: null,
      observed: false,
      observed_at: null,
      ...overrides,
    });
    const fiveHour = (used: number, resetsIn: number) =>
      limitWindow("five_hour", {
        kind: "session",
        used_percent: used,
        window_minutes: 300,
        resets_at: iso(resetsIn),
      });
    const weekly = (used: number, resetsIn: number) =>
      limitWindow("seven_day", {
        kind: "weekly",
        used_percent: used,
        window_minutes: 10_080,
        resets_at: iso(resetsIn),
      });
    const checked = iso(-checkedAgo);
    const account = (
      fields: Partial<AccountLimit> & Pick<AccountLimit, "id" | "provider">,
    ): AccountLimit => ({
      harness: null,
      label: null,
      plan: null,
      state: "ok",
      detail: null,
      windows: [],
      cooling_until: null,
      reset_credits: null,
      identity: null,
      detail_code: null,
      machines: [],
      also_in: [],
      aliases: [],
      read_on: null,
      stale: false,
      checked_at: checked,
      ...fields,
    });
    const seenAt = iso(-12 * MIN);
    // Another machine, signed in to the same Connect account; its snapshot
    // is 20 minutes old, so its section reads as stale.
    const orionAt = iso(-20 * MIN);
    const here = (observedAt: string) => ({
      id: "mch_atlas",
      label: "atlas",
      local: true,
      observed_at: observedAt,
    });
    const orion = { id: "mch_orion", label: "orion", local: false, observed_at: orionAt };
    const hubAccount = (fields: Partial<AccountLimit> & Pick<AccountLimit, "id" | "provider">) =>
      account({ machines: [here(checked), orion], ...fields });
    return {
      checked_at: checked,
      remote_state: "ok",
      share_failed: false,
      sources: [
        {
          id: "local",
          kind: "local",
          label: "",
          harnesses: ["claude_code", "codex", "opencode", "antigravity"],
          state: "ok",
          detail: null,
          checked_at: checked,
          machine: null,
          hub: null,
          stale: false,
          accounts: [
            account({
              id: "codex",
              provider: "codex",
              harness: "codex",
              label: email("dev"),
              plan: "Plus",
              reset_credits: 2,
              identity: "openai:email:mock-dev",
              // The same account is signed in on orion; it is listed once, here.
              machines: [here(checked), orion],
              also_in: [{ source_id: "local", kind: "local", label: "", machine: orion }],
              windows: [fiveHour(38, 2 * HOUR + 4 * MIN), weekly(61, 3 * DAY + 5 * HOUR)],
            }),
            account({
              id: "claude-code",
              provider: "claude",
              harness: "claude_code",
              label: email("dev"),
              plan: "Max",
              windows: [
                fiveHour(92, HOUR + 12 * MIN),
                weekly(40, 4 * DAY + 2 * HOUR),
                limitWindow("seven_day:opus", {
                  kind: "weekly",
                  label: "Opus",
                  used_percent: 100,
                  window_minutes: 10_080,
                  resets_at: iso(4 * DAY + 2 * HOUR),
                }),
              ],
            }),
            account({
              id: "opencode-go",
              provider: "opencode-go",
              harness: "opencode",
              label: "OpenCode Go",
              identity: "opencode-go:mock",
              windows: [
                limitWindow("go_rolling", {
                  kind: "session",
                  used_percent: 24,
                  window_minutes: 300,
                  resets_at: iso(3 * HOUR + 31 * MIN),
                }),
                limitWindow("go_weekly", {
                  kind: "weekly",
                  used_percent: 57,
                  window_minutes: 10_080,
                  resets_at: iso(2 * DAY + 11 * HOUR),
                }),
                limitWindow("go_monthly", {
                  kind: "monthly",
                  used_percent: 31,
                  resets_at: iso(18 * DAY + 4 * HOUR),
                }),
              ],
            }),
            account({
              id: "antigravity",
              provider: "antigravity",
              harness: "antigravity",
              label: email("dev"),
              identity: "google-account:mock",
              windows: [
                limitWindow("gemini-5h", {
                  kind: "session",
                  label: "Gemini",
                  used_percent: 25,
                  window_minutes: 300,
                  resets_at: iso(2 * HOUR + 48 * MIN),
                }),
                limitWindow("gemini-weekly", {
                  kind: "weekly",
                  label: "Gemini",
                  used_percent: 12,
                  window_minutes: 10_080,
                  resets_at: iso(5 * DAY + 7 * HOUR),
                }),
                limitWindow("3p-5h", {
                  kind: "session",
                  label: "Claude & GPT (shared)",
                  used_percent: 90,
                  window_minutes: 300,
                  resets_at: iso(52 * MIN),
                }),
              ],
            }),
          ],
        },
        {
          id: "home",
          kind: "proxy",
          label: "home",
          // orion reads the same proxy; its profile folded into this one.
          harnesses: ["opencode", "claude_code"],
          state: "ok",
          detail: null,
          checked_at: checked,
          machine: null,
          hub: "hub:mock-home",
          stale: false,
          accounts: [
            hubAccount({
              id: "3",
              provider: "claude",
              harness: "claude_code",
              label: email("work"),
              plan: "Max",
              windows: [fiveHour(12, 3 * HOUR + 40 * MIN), weekly(55, 2 * DAY + 9 * HOUR)],
            }),
            hubAccount({
              id: "4",
              provider: "claude",
              harness: "claude_code",
              label: email("side-project"),
              plan: "Pro",
              cooling_until: iso(47 * MIN),
              windows: [fiveHour(100, 47 * MIN), weekly(83, 5 * DAY + 3 * HOUR)],
            }),
            account({
              id: "5",
              provider: "codex",
              harness: "codex",
              label: email("ci"),
              plan: "Pro",
              windows: [
                limitWindow("primary", {
                  kind: "session",
                  used_percent: 22,
                  window_minutes: 300,
                  resets_at: iso(3 * HOUR + 18 * MIN),
                  observed: true,
                  observed_at: seenAt,
                }),
                limitWindow("secondary", {
                  kind: "weekly",
                  used_percent: 47,
                  window_minutes: 10_080,
                  resets_at: iso(6 * DAY + 4 * HOUR),
                  observed: true,
                  observed_at: seenAt,
                }),
              ],
            }),
            account({
              id: "6",
              provider: "synthetic",
              label: "synthetic-main",
              plan: "Standard",
              windows: [
                limitWindow("subscription:requests", {
                  kind: "session",
                  label: "Requests",
                  used_percent: 18,
                  window_minutes: 300,
                  resets_at: iso(4 * HOUR + 10 * MIN),
                }),
                limitWindow("credits:weekly", {
                  kind: "credits",
                  label: "Weekly credits",
                  used: 7.6,
                  limit: 20,
                  unit: "USD",
                  resets_at: iso(2 * DAY + 6 * HOUR),
                }),
              ],
            }),
            account({
              id: "7",
              provider: "claude",
              harness: "claude_code",
              label: email("old"),
              state: "disabled",
            }),
          ],
        },
        {
          id: "lab",
          kind: "proxy",
          label: "lab",
          harnesses: [],
          state: "management_key_missing",
          detail: "no management key is saved for this profile",
          checked_at: checked,
          machine: null,
          hub: null,
          stale: false,
          accounts: [],
        },
        {
          id: "local",
          kind: "local",
          label: "",
          harnesses: ["claude_code", "codex"],
          state: "ok",
          detail: null,
          checked_at: orionAt,
          machine: orion,
          hub: null,
          stale: true,
          accounts: [
            account({
              id: "claude-code",
              provider: "claude",
              harness: "claude_code",
              label: email("orion"),
              plan: "Pro",
              identity: "claude:email:mock-orion",
              checked_at: orionAt,
              machines: [orion],
              windows: [fiveHour(46, 3 * HOUR + 2 * MIN), weekly(71, 6 * DAY + 1 * HOUR)],
            }),
          ],
        },
      ],
    };
  }

  private attachmentsFor(ids: string[]): Attachment[] {
    const attachments: Attachment[] = [];
    for (const id of ids) {
      const blob = this.blobs.get(id);
      if (!blob) continue;
      attachments.push({
        id,
        name: blob.name,
        mime: blob.mime,
        size: blob.size,
        local_path: "",
      });
    }
    return attachments;
  }

  private handleBinary(data: ArrayBuffer | Uint8Array): void {
    const frame = decodeFrame(data);
    if (!frame || frame.kind !== BinaryKind.BlobChunk) return;
    const uploadId = this.uploadsByStream.get(frame.streamId);
    const upload = uploadId ? this.uploads.get(uploadId) : undefined;
    if (!upload) return;
    if (frame.seq < upload.nextSeq) {
      this.ackChunk(frame.streamId, frame.seq);
      return;
    }
    if (frame.seq > upload.nextSeq) return;
    if (upload.received + frame.payload.length > upload.size) return;
    upload.chunks.push(frame.payload.slice());
    upload.received += frame.payload.length;
    upload.nextSeq = frame.seq + 1;
    this.ackChunk(frame.streamId, frame.seq);
  }

  private ackChunk(streamId: number, seq: number): void {
    if (this.disposed) return;
    const encoded = encodeFrame(BinaryKind.Ack, streamId, seq);
    this.handlers.onBinary?.(encoded.buffer as ArrayBuffer);
  }

  private streamBlob(streamId: number, bytes: Uint8Array): void {
    const chunkSize = 64 * 1024;
    let offset = 0;
    const send = () => {
      if (this.disposed || offset >= bytes.length) return;
      const slice = bytes.subarray(offset, Math.min(offset + chunkSize, bytes.length));
      const encoded = encodeFrame(
        BinaryKind.BlobChunk,
        streamId,
        Math.floor(offset / chunkSize),
        slice,
      );
      this.handlers.onBinary?.(encoded.buffer as ArrayBuffer);
      offset += slice.length;
      if (offset < bytes.length) this.later(0, send);
    };
    this.later(0, send);
  }

  private runTurn(
    threadId: string,
    prompt: string,
    turnId: string,
    attachments: Attachment[] = [],
  ): void {
    const entry = this.threads.get(threadId);
    if (!entry || this.disposed) return;

    const itemId = uid("msg");
    entry.summary = {
      ...entry.summary,
      active_turn_id: turnId,
      tab: "working",
      agent_state: "thinking",
      needs_attention: false,
      pending_guest_requests: 0,
      unread: false,
      last_activity: iso(),
    };
    this.emit(threadId, { type: "thread_upserted", ...entry.summary });
    this.emit(threadId, {
      type: "turn_started",
      thread_id: threadId,
      turn_id: turnId,
      started_at: iso(),
    });
    this.emit(threadId, userMessage(threadId, turnId, uid("msg"), prompt, attachments));

    const reply =
      "\n\nI'll start by mapping the relevant files, then make the smallest change that explains the failure. " +
      "I’ll keep the branch clean and report the command output before touching anything irreversible.";
    if (prompt.includes("[rein-limit]")) {
      this.later(900, () => this.mockLimit(threadId, turnId));
      return;
    }
    const startedAt = Date.now();
    let offset = 0;
    // The conversation grows by this turn's prompt and the reply so far.
    const contextBase = (this.threads.get(threadId)?.summary.context_tokens ?? 0) + 2_400;
    const contextWindow = this.threads.get(threadId)?.summary.context_window ?? null;
    const contextAt = (written: number) => contextBase + Math.round(written / 3);
    const tick = () => {
      if (this.disposed) return;
      if (offset >= reply.length) {
        this.emit(threadId, assistantMessage(threadId, turnId, itemId, reply));
        this.emit(threadId, {
          type: "tool_call",
          thread_id: threadId,
          turn_id: turnId,
          tool_call: toolCall({
            tool_call_id: uid("tool"),
            name: "Bash",
            summary: "pnpm test --filter auth",
            status: "running",
            completed_at: null,
            started_at: iso(),
          }),
        });
        this.later(1_200, () => {
          if (this.disposed) return;
          const lastTool = [...(this.threads.get(threadId)?.events ?? [])]
            .reverse()
            .find((event) => event.type === "tool_call");
          if (lastTool?.type === "tool_call") {
            this.emit(threadId, {
              type: "tool_call",
              thread_id: threadId,
              turn_id: turnId,
              tool_call: {
                ...lastTool.tool_call,
                status: "completed",
                completed_at: iso(),
                stats: { kind: "tests", passed: 48, failed: 0 },
              },
            });
          }
          this.emit(threadId, {
            type: "turn_completed",
            thread_id: threadId,
            turn_id: turnId,
            usage: usage(8_400, 1_900, 24_000, 14_000),
            status: "completed",
            changes: turnChanges(threadId, turnId),
          });
          this.sendUsage({
            type: "usage_tick",
            thread_id: threadId,
            run_id: turnId,
            usage: usage(8_400, 1_900, 24_000, 14_000),
            ttft_ms: 610,
            tps: 61,
            estimated_tokens: 0,
            context_tokens: contextAt(reply.length),
            context_window: contextWindow,
            elapsed_ms: 24_000,
            tool_ms: 1_200,
            at: iso(),
          });
          const thread = this.threads.get(threadId);
          if (thread) {
            const finished = { ...thread.summary };
            delete finished.active_turn_id;
            thread.summary = {
              ...finished,
              tab: "done",
              agent_state: "done",
              unread: true,
              last_activity: iso(),
              // The finished turn adds to what earlier turns spent.
              usage: addUsage(finished.usage, usage(8_400, 1_900, 24_000, 14_000)),
              context_tokens: contextAt(reply.length),
              context_fill_percent: mockContextFill(contextAt(reply.length), contextWindow),
              // Claude Code and Codex predict the next message (ADR-143).
              ...(this.lifecycleSettings.suggest_next_prompt !== false &&
              (finished.harness === "claude_code" || finished.harness === "codex")
                ? {
                    suggested_prompt: {
                      text: MOCK_FOLLOW_UPS[prompt.length % MOCK_FOLLOW_UPS.length] ?? "",
                      turn_id: turnId,
                    },
                  }
                : {}),
            };
            this.emit(threadId, { type: "thread_upserted", ...thread.summary });
            this.promoteMockQueue(threadId);
          }
        });
        return;
      }
      const size = 8 + Math.floor(Math.random() * 14);
      const chunk = reply.slice(offset, offset + size);
      offset += size;
      const elapsed = Date.now() - startedAt;
      this.sendUsage({
        type: "usage_tick",
        thread_id: threadId,
        run_id: turnId,
        usage: usage(
          2_400,
          Math.max(24, Math.round(offset / 3)),
          elapsed,
          Math.round(offset * 0.9),
        ),
        ttft_ms: 420,
        tps: elapsed > 0 ? Math.round(offset / 3 / (elapsed / 1000)) : null,
        // Like Claude Code, the reply is counted from its text until the
        // request ends.
        estimated_tokens: Math.max(24, Math.round(offset / 3)),
        context_tokens: contextAt(offset),
        context_window: contextWindow,
        elapsed_ms: elapsed,
        tool_ms: 0,
        at: iso(),
      });
      this.emit(threadId, {
        type: "message_delta",
        thread_id: threadId,
        turn_id: turnId,
        item_id: itemId,
        text: chunk,
      });
      this.later(110, tick);
    };
    this.later(320, tick);
  }

  private startLiveStream(threadId: string): void {
    if (this.startedStreams.has(threadId)) return;
    this.startedStreams.add(threadId);

    const entry = this.threads.get(threadId);
    if (!entry) return;
    const turn = [...entry.events]
      .reverse()
      .find(
        (event): event is Extract<Event, { type: "turn_started" }> => event.type === "turn_started",
      );
    if (!turn) return;

    const itemId = `msg_${threadId}_live`;
    const text = continuedText;
    let offset = 0;
    let ticks = 0;

    const tick = () => {
      if (this.disposed) return;
      ticks += 1;
      if (offset >= text.length) {
        this.emit(threadId, assistantMessage(threadId, turn.turn_id, itemId, text));
        this.emit(threadId, {
          type: "agent_state_changed",
          thread_id: threadId,
          state: "thinking",
        });
        const thread = this.threads.get(threadId);
        if (thread) {
          thread.summary = { ...thread.summary, agent_state: "thinking", last_activity: iso() };
          this.emit(threadId, { type: "thread_upserted", ...thread.summary });
        }
        this.startedStreams.delete(threadId);
        return;
      }
      const size = 6 + Math.floor(Math.random() * 12);
      const chunk = text.slice(offset, offset + size);
      offset += size;
      this.emit(threadId, {
        type: "message_delta",
        thread_id: threadId,
        turn_id: turn.turn_id,
        item_id: itemId,
        text: chunk,
      });

      if (ticks % 9 === 0) {
        const tool = toolCall({
          tool_call_id: uid("tool"),
          name: ticks % 18 === 0 ? "Grep" : "Read",
          summary:
            ticks % 18 === 0
              ? '"retry|jitter" · 7 matches'
              : "crates/rein-transport/src/session.rs · 318 lines",
          status: "running",
          completed_at: null,
          started_at: iso(),
        });
        this.emit(threadId, {
          type: "tool_call",
          thread_id: threadId,
          turn_id: turn.turn_id,
          tool_call: tool,
        });
        this.emit(threadId, {
          type: "agent_state_changed",
          thread_id: threadId,
          state: "running_tool",
        });
      } else if (ticks % 9 === 4) {
        this.emit(threadId, { type: "agent_state_changed", thread_id: threadId, state: "reading" });
      }

      if (ticks % 6 === 0) {
        const thread = this.threads.get(threadId);
        if (thread) {
          thread.summary = { ...thread.summary, last_activity: iso() };
          this.emit(threadId, { type: "thread_upserted", ...thread.summary });
        }
      }

      this.later(420, tick);
    };

    this.later(420, tick);
  }

  private finishApproval(approval: MockApproval, approved: boolean): void {
    const entry = this.threads.get(approval.threadId);
    if (!entry) return;

    this.emit(approval.threadId, {
      type: "agent_state_changed",
      thread_id: approval.threadId,
      state: approved ? "running_tool" : "done",
    });

    if (!approved) {
      this.emit(approval.threadId, {
        type: "turn_completed",
        thread_id: approval.threadId,
        turn_id: approval.turnId,
        usage: entry.summary.usage,
        status: "interrupted",
      });
      entry.summary = {
        ...entry.summary,
        tab: "done",
        agent_state: "done",
        unread: true,
        needs_attention: false,
        pending_guest_requests: 0,
        last_activity: iso(),
      };
      this.emit(approval.threadId, { type: "thread_upserted", ...entry.summary });
      return;
    }

    this.emit(approval.threadId, {
      type: "tool_call",
      thread_id: approval.threadId,
      turn_id: approval.turnId,
      tool_call: toolCall({
        tool_call_id: uid("tool"),
        name: "Bash",
        summary: "CI=1 pnpm test --filter auth --repeat 3 · 3 passed",
        status: "completed",
        output: "48 tests passed in 12.4 s (3 runs)",
        started_at: iso(),
        completed_at: iso(1_000),
      }),
    });

    const itemId = uid("msg");
    const text =
      "\n\nThe race is confirmed: all three CI runs failed on the first lookup, then passed once the pool was lazy. I pinned the clock in tests/setup.ts and added a regression test that advances timers before the pool resolves.";
    let offset = 0;
    const tick = () => {
      if (this.disposed) return;
      if (offset >= text.length) {
        this.emit(
          approval.threadId,
          assistantMessage(approval.threadId, approval.turnId, itemId, text),
        );
        this.emit(approval.threadId, {
          type: "turn_completed",
          thread_id: approval.threadId,
          turn_id: approval.turnId,
          usage: usage(24_600, 6_100, 68_000, 58_000),
          status: "completed",
          changes: turnChanges(approval.threadId, approval.turnId),
        });
        const thread = this.threads.get(approval.threadId);
        if (thread) {
          thread.summary = {
            ...thread.summary,
            tab: "done",
            agent_state: "done",
            unread: true,
            needs_attention: false,
            pending_guest_requests: 0,
            last_activity: iso(),
          };
          this.emit(approval.threadId, { type: "thread_upserted", ...thread.summary });
        }
        return;
      }
      const size = 8 + Math.floor(Math.random() * 10);
      const chunk = text.slice(offset, offset + size);
      offset += size;
      this.emit(approval.threadId, {
        type: "message_delta",
        thread_id: approval.threadId,
        turn_id: approval.turnId,
        item_id: itemId,
        text: chunk,
      });
      this.later(110, tick);
    };
    this.later(350, tick);
  }

  private emitSubagent(
    view: SubagentView,
    type: "subagent_spawned" | "subagent_updated" | "subagent_finished",
  ): void {
    this.emit(view.parent_thread_id, {
      type,
      parent_thread_id: view.parent_thread_id,
      subagent: view,
    });
  }

  /** Walks a freshly spawned child through a short, plausible run. */
  private advanceSubagent(id: string): void {
    this.later(700, () => {
      const view = this.subagents.get(id);
      if (view?.state !== "starting") return;
      view.state = "running";
      view.agent_state = "thinking";
      view.started_at = iso();
      view.child_thread_id = view.child_thread_id ?? uid("thr");
      view.progress = {
        turns_started: 1,
        turns_completed: 0,
        tokens: 900,
        elapsed_ms: 700,
        current: "Planning the change",
      };
      this.emitSubagent(view, "subagent_updated");
      this.tickSubagent(id, 1);
    });
  }

  private tickSubagent(id: string, turn: number): void {
    this.later(1_400, () => {
      const view = this.subagents.get(id);
      if (view?.state !== "running") return;
      const turns = turn + 1;
      const tokens = view.progress.tokens + 1_800 + turn * 400;
      const elapsed = view.progress.elapsed_ms + 1_400;
      if (turns > 3) {
        view.state = "completed";
        view.agent_state = "done";
        view.finished_at = iso();
        view.progress = {
          turns_started: turns,
          turns_completed: turns,
          tokens,
          elapsed_ms: elapsed,
          current: null,
        };
        view.result = {
          text: `Finished: ${view.task}.`,
          usage: {
            input_tokens: Math.round(tokens * 0.7),
            output_tokens: Math.round(tokens * 0.3),
            cached_input_tokens: 0,
            cost_micros: 0,
            duration_ms: elapsed,
            generation_ms: elapsed,
            tps: 0,
          },
          files_changed: [],
          error: null,
        };
        this.emitSubagent(view, "subagent_finished");
        return;
      }
      view.agent_state = turn % 2 === 0 ? "reading" : "editing";
      view.progress = {
        turns_started: turns,
        turns_completed: turns - 1,
        tokens,
        elapsed_ms: elapsed,
        current: turn % 2 === 0 ? "Reading the diff" : "Applying the change",
      };
      this.emitSubagent(view, "subagent_updated");
      this.tickSubagent(id, turns);
    });
  }

  /** The user message a rewind names, with its position in the thread. */
  private userItemAt(
    entry: MockThread,
    itemId: string,
  ): { index: number; text: string; attachments: Attachment[] } | null {
    const index = entry.events.findIndex(
      (event) =>
        event.type === "item_completed" &&
        event.item.kind === "message" &&
        event.item.role === "user" &&
        event.item.item_id === itemId,
    );
    if (index < 0) return null;
    const event = entry.events[index];
    if (event?.type !== "item_completed" || event.item.kind !== "message") return null;
    return {
      index,
      text: event.item.text,
      attachments: event.item.attachments,
    };
  }

  /** A drag's neighbour keys (`thread_lifecycle` 3), written after the moved thread. */
  private arrangeNeighbours(
    field: "pin_order_key" | "active_order_key",
    keys: ThreadOrderKey[] | undefined,
  ): void {
    for (const { thread_id, order_key } of keys ?? []) {
      const entry = this.threads.get(thread_id);
      if (!entry) continue;
      entry.summary = { ...entry.summary, [field]: order_key };
      this.emit(thread_id, { type: "thread_upserted", ...entry.summary });
    }
  }

  private emit(threadId: string, event: Event): void {
    if (this.disposed) return;
    const seq = this.seq + 1;
    this.seq = seq;
    const entry = this.threads.get(threadId);
    if (entry) {
      entry.events.push(event);
      entry.wire.push({ seq, event });
    }
    if (event.type === "approval_requested") {
      this.approvals.set(event.approval_id, {
        threadId,
        approvalId: event.approval_id,
        turnId: event.turn_id,
      });
    }
    this.sendEvent(seq, event);
  }

  private sendEvent(seq: number, event: Event): void {
    const frame: ServerFrame = { kind: "event", seq, event };
    this.handlers.onMessage(wire(frame));
  }

  /** The name this mock computer goes by: the one it was given, or its host's. */
  private computerName(): string {
    const host = this.computer?.host ?? "atlas";
    return mockComputerNames.get(host) ?? host;
  }

  /** Sends a non-journaled event at the current watermark (fs hints, search). */
  private sendTransient(event: Event): void {
    if (this.disposed) return;
    this.sendEvent(this.seq, event);
  }

  /** Sends a journaled host event and advances the watermark. */
  private emitGlobal(event: Event): void {
    if (this.disposed) return;
    const seq = this.seq + 1;
    this.seq = seq;
    this.sendEvent(seq, event);
  }

  /**
   * The catalogues the daemon would report: each harness's native list, a
   * proxy-routed harness's profile catalogue (no alias), and one list per
   * configured agent.
   */
  private harnessModelCatalogs(only: HarnessKind | null): HarnessModelCatalog[] {
    const revision = Date.now() * 1000;
    const catalogs: HarnessModelCatalog[] = [];
    for (const harness of Object.keys(MOCK_HARNESS_MODELS) as Exclude<HarnessKind, "acp">[]) {
      if (only && only !== harness) continue;
      const routed = this.proxyProfiles.find((profile) =>
        profile.harnesses.some((override) => override.harness === harness && override.enabled),
      );
      // A routed harness lists the catalogue of the key its toggle uses, as
      // the daemon does.
      const chosen = routed?.harnesses.find((row) => row.harness === harness)?.access_key;
      const accessKey = routed
        ? ((routed.access_keys ?? []).find((key) => key.id === chosen)?.id ??
          routed.access_keys?.[0]?.id ??
          null)
        : null;
      const proxyModels = routed
        ? (
            this.proxyCatalogs.get(mockCatalogKey(routed.id, accessKey)) ??
            mockProxyCatalog(routed.id, accessKey)
          ).models
        : [];
      catalogs.push({
        harness,
        status: "ready",
        models: routed
          ? proxyModels.map((model) => mockModel(model.id, model.display_name ?? null, false, []))
          : MOCK_HARNESS_MODELS[harness],
        source: routed
          ? { kind: "proxy", profile_id: routed.id, access_key: accessKey }
          : { kind: "harness" },
        fetched_at: iso(),
        error: null,
        refreshing: false,
        revision,
      });
    }
    if (!only || only === "acp") {
      for (const agent of this.acpAgents) {
        catalogs.push({
          harness: "acp",
          agent_id: agent.id,
          status: agent.installed ? "ready" : "unavailable",
          models: agent.installed
            ? agent.models.map((model, index) =>
                // The first stands in for the model its session opens on.
                mockModel(model.id, model.name, index === 0, []),
              )
            : [],
          source: { kind: "harness" },
          fetched_at: agent.installed ? iso() : null,
          error: null,
          refreshing: false,
          revision,
        });
      }
    }
    return catalogs;
  }

  private sendHarnessModels(catalog: HarnessModelCatalog): void {
    if (this.disposed) return;
    this.handlers.onMessage(wire({ kind: "harness_models_event", catalog }));
  }

  private sendHarness(event: HarnessUpdateEvent): void {
    if (this.disposed) return;
    this.handlers.onMessage(wire({ kind: "harness_event", event }));
  }

  /**
   * Runs a believable vendor install for a missing harness (ADR-161): the
   * daemon's setup events, then the row as installed.
   */
  private installHarness(id: number, harness: HarnessKind): void {
    const row = this.harnessVersions.find((candidate) => candidate.harness === harness);
    if (!row || row.installed !== null || row.install?.kind !== "available") {
      this.err(
        id,
        "unsupported",
        `rein doesn't know how to install ${harnessName(harness)} here.`,
        "Install it with the vendor's instructions, then check again.",
      );
      return;
    }
    const command = row.install.command;
    this.ok(id, { type: "ack" });
    const send = (event: HarnessSetupEvent) => {
      if (this.disposed) return;
      this.handlers.onMessage(wire({ kind: "harness_setup_event", event }));
    };
    send({ type: "started", harness, step: "install", command });
    const lines = ["Downloading installer…", "Installing to ~/.local/bin…", "Done."];
    lines.forEach((line, index) => {
      this.later(400 * (index + 1), () =>
        send({ type: "output", harness, step: "install", stream: "stdout", line }),
      );
    });
    this.later(400 * (lines.length + 1), () => {
      const version = row.latest ?? "1.0.0";
      this.harnessVersions = this.harnessVersions.map((candidate) =>
        candidate.harness === harness
          ? (({ install: _offer, ...rest }) => ({
              ...rest,
              installed: version,
              update_available: false,
              path: "/home/you/.local/bin/agy",
            }))(candidate)
          : candidate,
      );
      send({
        type: "finished",
        harness,
        step: "install",
        outcome: "done",
        message: `Installed ${harnessName(harness)} ${version}.`,
      });
    });
  }

  /** Streams a believable update, then re-reads the version like the daemon. */
  private updateHarness(id: number, harness: HarnessKind): void {
    const row = this.harnessVersions.find((candidate) => candidate.harness === harness);
    const runnable = row && row.method.kind !== "manual" && row.method.kind !== "unavailable";
    if (!row || !runnable) {
      this.err(
        id,
        "unsupported",
        "rein cannot update this harness automatically on this host.",
        "Run the command shown in Settings yourself.",
      );
      return;
    }
    if (this.harnessUpdating.has(harness)) {
      // Like the daemon (ADR-138): a second ask joins the running update.
      this.ok(id, { type: "ack" });
      return;
    }
    if (harness === "claude_code" && this.mockTurnRunning("claude_code")) {
      this.err(
        id,
        "conflict",
        "Claude Code is working on a turn.",
        "Finish or stop the turn, then try again.",
      );
      return;
    }
    this.harnessUpdating.add(harness);
    this.ok(id, { type: "ack" });
    const lines =
      row.method.kind === "self_update"
        ? ["Checking for updates…", `Downloading ${row.latest}…`, "Installed."]
        : row.method.kind === "homebrew"
          ? [
              `==> Upgrading ${row.method.name}`,
              `🍺  ${row.method.name} ${row.latest} was installed`,
            ]
          : [`Progress: resolved 1, added 1, done`, `${row.method.kind}: updated`];
    lines.forEach((line, index) => {
      this.later(350 * (index + 1), () =>
        this.sendHarness({ type: "output", harness, stream: "stdout", line }),
      );
    });
    this.later(350 * (lines.length + 1), () => {
      const from = row.installed;
      const to = row.latest;
      this.harnessVersions = this.harnessVersions.map((candidate) =>
        candidate.harness === harness
          ? { ...candidate, installed: to, update_available: false }
          : candidate,
      );
      this.harnessUpdating.delete(harness);
      this.sendHarness({
        type: "finished",
        harness,
        ok: true,
        message: `Updated ${harnessName(harness)} from ${from} to ${to}.`,
        from_version: from,
        to_version: to,
      });
    });
  }

  /**
   * Replaces one thread's queue and republishes the summary that counts it.
   *
   * The rows never ride in the summary: the mock behaves like the daemon, where
   * a full queue can be larger than one transport frame.
   */
  private setMockQueue(threadId: string, queued: QueuedMessage[]): void {
    const entry = this.threads.get(threadId);
    if (!entry) return;
    entry.queued = queued;
    entry.queueRevision = (entry.queueRevision ?? 0) + 1;
    entry.summary = {
      ...entry.summary,
      queued_count: queued.length,
      queue_revision: entry.queueRevision,
    };
  }

  /** Starts the next queued message once a mock turn finishes. */
  private promoteMockQueue(threadId: string): void {
    const entry = this.threads.get(threadId);
    const next = entry?.queued?.[0];
    if (!entry || !next) return;
    const rest = (entry.queued ?? []).slice(1);
    this.setMockQueue(threadId, rest);
    this.later(160, () => this.runTurn(threadId, next.text, uid("turn"), next.attachments));
  }

  private mockTurnRunning(harness: HarnessKind): boolean {
    for (const thread of this.threads.values()) {
      if (thread.summary.harness === harness && thread.summary.tab === "working") return true;
    }
    return false;
  }

  private ok(id: number, result: ResponseBody): void {
    if (this.disposed) return;
    const frame: ServerFrame = { kind: "response", id, result: { Ok: result } };
    this.handlers.onMessage(wire(frame));
  }

  private expand(path: string): string {
    const trimmed = path.trim().replace(/\/+$/, "") || "/";
    if (trimmed === "~") return "/home/you";
    if (trimmed.startsWith("~/")) return `/home/you/${trimmed.slice(2)}`;
    return trimmed;
  }

  private browse(path: string | null): DirectoryListing | null {
    const target = this.expand(path ?? "~");
    if (!this.folders.has(target)) return null;
    const entries = [...this.folders.entries()]
      .filter(([candidate]) => {
        const parent = candidate.slice(0, candidate.lastIndexOf("/")) || "/";
        return parent === target && candidate !== target;
      })
      .map(([candidate, info]) => ({
        name: candidate.slice(candidate.lastIndexOf("/") + 1),
        path: candidate,
        git: info.git,
      }))
      .sort((left, right) => left.name.localeCompare(right.name));
    const parent = target.slice(0, target.lastIndexOf("/")) || null;
    return {
      path: target,
      parent: parent && parent !== target ? parent : null,
      home: "/home/you",
      entries,
      git: this.folders.get(target)?.git ?? false,
    };
  }

  private addProject(id: number, host: string, source: ProjectSource, name: string | null): void {
    let path: string;
    let git = false;
    if (source.type === "existing") {
      path = this.expand(source.path);
      if (!this.folders.has(path)) {
        this.err(id, "invalid_request", `${path} is not a folder`, "Pick an existing folder.");
        return;
      }
      git = this.folders.get(path)?.git ?? false;
    } else {
      const parent = this.expand(source.parent);
      const folder =
        source.type === "new_folder"
          ? source.name.trim()
          : ((source.name?.trim() ||
              source.url
                .trim()
                .replace(/\/+$/, "")
                .split(/[/:]/)
                .pop()
                ?.replace(/\.git$/, "")) ??
            "");
      if (!folder || folder.includes("/") || folder.startsWith("-") || folder === "..") {
        this.err(id, "invalid_request", `“${folder}” is not a folder name`, "Use one folder name.");
        return;
      }
      path = `${parent}/${folder}`;
      if (this.folders.has(path)) {
        this.err(
          id,
          "invalid_request",
          `${path} already exists`,
          "Choose another name, or open the existing folder instead.",
        );
        return;
      }
      if (
        source.type === "clone" &&
        !/^(https?:|git@|ssh:|[\w.-]+\/[\w.-]+$)/.test(source.url.trim())
      ) {
        this.err(
          id,
          "invalid_request",
          `“${source.url}” is not a repository URL`,
          "Paste an HTTPS or SSH clone URL, or type owner/repo for GitHub.",
        );
        return;
      }
      git = source.type === "clone" || source.git_init;
      this.folders.set(path, { git });
    }
    const existing = this.projects.find((entry) => entry.path === path);
    if (existing) {
      this.ok(id, { type: "project", project: existing });
      return;
    }
    const project: Project = {
      id: uid("prj"),
      host,
      path,
      name: name?.trim() || path.slice(path.lastIndexOf("/") + 1),
      created_at: iso(),
      git,
    };
    this.projects = [...this.projects, project];
    // A clone takes a moment on a real host; mirror that so the busy state shows.
    const delay = source.type === "clone" ? 900 : 120;
    window.setTimeout(() => this.ok(id, { type: "project", project }), delay);
  }

  private projectSettings() {
    return {
      managed_root: this.managedRoot ?? "/home/you/rein",
      default_managed_root: "/home/you/rein",
    };
  }

  private updateClone(cloneId: string, patch: Partial<ProjectClone>): void {
    const current = this.clones.get(cloneId);
    if (!current) return;
    const clone = { ...current, ...patch };
    this.clones.set(cloneId, clone);
    if (this.disposed) return;
    const frame: ServerFrame = { kind: "project_clone_event", event: { clone } };
    this.handlers.onMessage(wire(frame));
  }

  /**
   * A clone that moves through git's stages over about a minute, so the
   * progress bar, its amounts and Cancel can be seen and photographed.
   */
  private startClone(
    id: number,
    host: string,
    url: string,
    parent: string | null,
    folder: string | null,
    name: string | null,
    submissionId?: string,
  ): void {
    const trimmed = url.trim();
    if (!/^(https?:|git@|ssh:|[\w.-]+\/[\w.-]+$)/.test(trimmed)) {
      this.err(
        id,
        "invalid_request",
        `“${url}” is not a repository URL`,
        "Paste an HTTPS or SSH clone URL, or type owner/repo for GitHub.",
      );
      return;
    }
    const root = parent ? this.expand(parent) : (this.managedRoot ?? "/home/you/rein");
    this.folders.set(root, this.folders.get(root) ?? { git: false });
    const repo =
      folder?.trim() ||
      trimmed
        .replace(/\/+$/, "")
        .split(/[/:]/)
        .pop()
        ?.replace(/\.git$/, "") ||
      "repo";
    const path = `${root}/${repo}`;
    const display = /^[\w.-]+\/[\w.-]+$/.test(trimmed)
      ? `https://github.com/${trimmed.replace(/\.git$/, "")}.git`
      : trimmed;
    const existing = this.projects.find((entry) => entry.path === path);
    const clone: ProjectClone = {
      clone_id: uid("cln"),
      host,
      url: display,
      path,
      state: existing ? "done" : "running",
      stage: existing ? "checkout" : "connecting",
      stage_percent: existing ? 100 : null,
      percent: existing ? 100 : null,
      received_bytes: null,
      bytes_per_second: null,
      stalled: false,
      error: null,
      project: existing ?? null,
      reused: Boolean(existing),
      started_at: iso(),
      finished_at: existing ? iso() : null,
      ...(submissionId ? { submission_id: submissionId } : {}),
    };
    this.clones.set(clone.clone_id, clone);
    this.ok(id, { type: "project_clone", clone });
    if (existing) return;

    const total = 1_480_000_000;
    const running = () => this.clones.get(clone.clone_id)?.state === "running";
    const step = (at: number, patch: () => Partial<ProjectClone>) =>
      this.later(at, () => {
        if (running()) this.updateClone(clone.clone_id, patch());
      });
    step(600, () => ({ stage: "counting", stage_percent: 38 }));
    step(1_200, () => ({ stage: "counting", stage_percent: 100 }));
    for (let tick = 0; tick <= 60; tick += 1) {
      const share = tick / 60;
      step(1_600 + tick * 900, () => ({
        stage: "receiving",
        stage_percent: Math.round(share * 100),
        percent: Math.round(share * 80),
        received_bytes: Math.round(total * share),
        bytes_per_second: 24_600_000 + (tick % 5) * 410_000,
      }));
    }
    step(57_000, () => ({
      stage: "resolving",
      stage_percent: 60,
      percent: 87,
      bytes_per_second: null,
    }));
    step(59_000, () => ({ stage: "checkout", stage_percent: 50, percent: 96 }));
    this.later(61_000, () => {
      if (!running()) return;
      this.folders.set(path, { git: true });
      const project: Project = {
        id: uid("prj"),
        host,
        path,
        name: name?.trim() || repo,
        created_at: iso(),
        git: true,
      };
      this.projects = [...this.projects, project];
      this.updateClone(clone.clone_id, {
        state: "done",
        stage_percent: 100,
        percent: 100,
        project,
        finished_at: iso(),
      });
    });
  }

  /** Refuses one more subagent of a thread at the limit (ADR-273), as the daemon does. */
  private refusedAtSubagentLimit(id: number, parent: ThreadId): boolean {
    const limit = this.lifecycleSettings.max_active_subagents ?? 0;
    const active = [...this.subagents.values()].filter(
      (view) =>
        view.parent_thread_id === parent &&
        !["completed", "failed", "cancelled", "budget_exceeded"].includes(view.state),
    ).length;
    if (limit === 0 || active < limit) return false;
    this.err(
      id,
      "conflict",
      `This thread has ${active} subagent${active === 1 ? "" : "s"} at work, and this computer allows ${limit} at once. Wait for one to finish or stop one, then try again. The limit is in Settings, under Threads.`,
      "Wait for one to finish or stop one, then try again",
    );
    return true;
  }

  private err(id: number, code: ProtoError["code"], message: string, hint: string | null): void {
    if (this.disposed) return;
    const frame: ServerFrame = { kind: "response", id, result: { Err: { code, message, hint } } };
    this.handlers.onMessage(wire(frame));
  }

  private later(ms: number, fn: () => void): void {
    if (this.disposed) return;
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      if (!this.disposed) fn();
    }, ms);
    this.timers.add(timer);
  }
}

/** The one sample branch with commits not yet merged into HEAD. */
const MOCK_UNMERGED_BRANCH = "rein/sa-b71d04aa";

/** The sample agent checkout that holds a submodule of the repository. */
const MOCK_SUBMODULE_PATH = "/home/you/code/api/.claude/worktrees/agent-a41c9e0d";

/**
 * Workspaces of the sample threads. A row that is one of them, or holds one
 * anywhere inside it, is a thread workspace that Clear all leaves alone.
 */
const MOCK_THREAD_WORKSPACES = [
  "/home/you/.t3/worktrees/api/feature-search-index",
  "/home/you/code/api/.claude/worktrees/agent-77e0b3f1/packages/web",
];

/** A path's components, split on both `/` and `\` (Windows paths too). */
function mockPathComponents(path: string): string[] {
  return path.split(/[\\/]/).filter((part) => part !== "");
}

/** Whether Clear all leaves this row alone, compared by whole path components. */
function isMockThreadWorkspace(entry: TrackedWorktree, workspaces: readonly string[]): boolean {
  if (entry.origin === "thread") return true;
  const root = mockPathComponents(entry.path);
  return workspaces.some((workspace) => {
    const parts = mockPathComponents(workspace);
    return parts.length >= root.length && root.every((part, index) => parts[index] === part);
  });
}

/**
 * What a clear does to the sample rows, as the daemon would decide it.
 *
 * Settings sends the explicit paths of the rows the user saw (for Clear all
 * too, with `bulk`); `paths: null` keeps other callers working. Clear all
 * (`bulk`, or no paths) never removes a thread workspace, by origin or by path,
 * and reports each one it leaves out as skipped.
 */
export function clearMockWorktrees(
  worktrees: readonly TrackedWorktree[],
  paths: readonly string[] | null,
  force: boolean,
  bulk: boolean,
  workspaces: readonly string[] = MOCK_THREAD_WORKSPACES,
): { removed: string[]; skipped: SkippedWorktree[] } {
  const removed: string[] = [];
  const skipped: SkippedWorktree[] = [];
  const targets =
    paths ?? worktrees.filter((entry) => entry.status !== "active").map((entry) => entry.path);
  const excludeThreads = bulk || paths === null;
  for (const path of targets) {
    const entry = worktrees.find((candidate) => candidate.path === path);
    const reason = !entry
      ? "not tracked"
      : excludeThreads && isMockThreadWorkspace(entry, workspaces)
        ? "is a thread workspace"
        : worktreeSkipReason(entry, force);
    if (reason) skipped.push({ path, reason });
    else removed.push(path);
  }
  return { removed, skipped };
}

/** What the automatic cleanup did (ADR-267): nothing yet while it is off. */
function mockCleanupReport(on: boolean): WorktreeCleanupReport {
  if (!on) return { checked_at: null, removed: [], kept: [] };
  const ago = (hours: number) => new Date(Date.now() - hours * 3_600_000).toISOString();
  const folder = "/home/you/.local/share/rein/worktrees/api";
  return {
    checked_at: ago(3),
    removed: [
      {
        path: `${folder}/rein-fix-login-loop`,
        branch: "rein/fix-login-loop",
        title: "Fix the login loop",
        removed_at: ago(3),
      },
    ],
    kept: [
      {
        path: `${folder}/rein-rate-limits`,
        branch: "rein/rate-limits",
        title: "Rate limits per key",
        reason: "not_merged",
      },
      {
        path: `${folder}/rein-search-index`,
        branch: "rein/search-index",
        title: "Rebuild the search index",
        reason: "refused",
        detail: "has uncommitted changes",
      },
    ],
  };
}

/** Why a clear leaves this worktree in place, or null when it can go. */
function worktreeSkipReason(entry: TrackedWorktree, force: boolean): string | null {
  if (entry.status === "active") {
    return `in use by ${entry.accessed_by.find((a) => a.working)?.title ?? "a thread"}`;
  }
  if (force) return null;
  if (entry.dirty) return "has uncommitted changes";
  if (entry.owned && entry.branch === MOCK_UNMERGED_BRANCH) {
    return `branch ${entry.branch} has unmerged commits`;
  }
  if (entry.path === MOCK_SUBMODULE_PATH) return "contains submodules";
  return null;
}

/**
 * Six worktrees: one in use, then a kept branch, an orphan, two agent
 * checkouts (one holding a thread's workspace) and a dirty one.
 */
function mockWorktrees(): TrackedWorktree[] {
  const repo = "/home/you/code/api";
  const minutes = (ago: number) => new Date(Date.now() - ago * 60_000).toISOString();
  const access = (title: string, working: boolean, ago: number) => ({
    thread_id: `mock-wt-${title.length}-${ago}`,
    title,
    subagent_id: null,
    working,
    last_seen: minutes(ago),
  });
  return [
    {
      path: "/home/you/.local/share/rein/subagents/3f9a1c2e/worktree",
      repo,
      branch: "rein/sa-3f9a1c2e",
      origin: "subagent",
      status: "active",
      exists: true,
      dirty: true,
      owned: true,
      subagent_id: "3f9a1c2e",
      task: "Add rate limiting to the session endpoints",
      accessed_by: [access("Rate limit session endpoints", true, 1)],
      first_seen: minutes(40),
      last_seen: minutes(1),
    },
    {
      path: "/home/you/.local/share/rein/subagents/b71d04aa/worktree",
      repo,
      branch: "rein/sa-b71d04aa",
      origin: "subagent",
      status: "orphaned",
      exists: true,
      dirty: false,
      owned: true,
      subagent_id: "b71d04aa",
      task: "Split the billing module",
      accessed_by: [access("Split the billing module", false, 1500)],
      first_seen: minutes(1600),
      last_seen: minutes(1500),
    },
    {
      path: "/home/you/code/api/.claude/worktrees/agent-a41c9e0d",
      repo,
      branch: "worktree-agent-a41c9e0d",
      origin: "harness",
      status: "settled",
      exists: true,
      dirty: false,
      owned: false,
      subagent_id: null,
      task: null,
      accessed_by: [access("Audit the auth middleware", false, 300)],
      first_seen: minutes(320),
      last_seen: minutes(300),
    },
    {
      path: "/home/you/code/api/.claude/worktrees/agent-77e0b3f1",
      repo,
      branch: "worktree-agent-77e0b3f1",
      origin: "harness",
      status: "settled",
      exists: true,
      dirty: false,
      owned: false,
      subagent_id: null,
      task: null,
      accessed_by: [access("Tidy the web package", false, 900)],
      first_seen: minutes(960),
      last_seen: minutes(900),
    },
    {
      path: "/home/you/.t3/worktrees/api/feature-search-index",
      repo,
      branch: "feature/search-index",
      origin: "thread",
      status: "settled",
      exists: true,
      dirty: true,
      owned: false,
      subagent_id: null,
      task: null,
      accessed_by: [access("Index usage events by harness", false, 2900)],
      first_seen: minutes(4000),
      last_seen: minutes(2900),
    },
    {
      path: "/home/you/.local/share/rein/subagents/0c52e7b8/worktree",
      repo,
      branch: "rein/sa-0c52e7b8",
      origin: "subagent",
      status: "settled",
      exists: false,
      dirty: null,
      owned: true,
      subagent_id: "0c52e7b8",
      task: "Rename harness instance ids",
      accessed_by: [access("Rename harness instance ids", false, 6000)],
      first_seen: minutes(6100),
      last_seen: minutes(6000),
    },
  ];
}

function mockAcpAgent(spec: AcpAgentSpec): AcpAgent {
  return {
    id: spec.id,
    name: spec.name,
    command: spec.command,
    // The view-scoped shape masks environment values and omits the literal
    // argument list; the edit form asks for the admin-scoped configuration.
    env: Object.fromEntries(Object.keys(spec.env).map((key) => [key, "•••"])),
    working_dir: spec.working_dir,
    installed: false,
    models: [],
    modes: [],
    efforts: [],
  };
}

function harnessName(harness: HarnessKind): string {
  return {
    claude_code: "Claude Code",
    codex: "Codex",
    opencode: "OpenCode",
    antigravity: "Antigravity",
    acp: "ACP agent",
  }[harness];
}

/**
 * Four harnesses in four states: the CLI's own updater, pnpm, Homebrew, and
 * one missing that rein can install (ADR-161).
 */
export function mockHarnessVersions(): HarnessVersionInfo[] {
  return [
    {
      harness: "claude_code",
      installed: "2.1.323",
      latest: "2.2.0",
      update_available: true,
      method: {
        kind: "self_update",
        program: "/home/you/.local/bin/claude",
        args: ["update"],
        command: "claude update",
      },
      path: "/home/you/.local/bin/claude",
    },
    {
      harness: "codex",
      installed: "0.168.0",
      latest: "0.169.0",
      update_available: true,
      method: {
        kind: "pnpm",
        package: "@openai/codex",
        command: "pnpm add -g @openai/codex@latest",
      },
      path: "/home/you/.local/share/pnpm/codex",
    },
    {
      harness: "opencode",
      installed: "2.2.7",
      latest: "2.3.0",
      update_available: true,
      method: {
        kind: "homebrew",
        name: "opencode",
        cask: false,
        command: "brew upgrade opencode",
      },
      path: "/opt/homebrew/bin/opencode",
    },
    {
      harness: "antigravity",
      installed: null,
      latest: null,
      update_available: false,
      method: { kind: "unavailable" },
      path: null,
      install: {
        kind: "available",
        command: "curl -fsSL https://antigravity.google/cli/install.sh | bash",
      },
    },
  ];
}

export function createMockTransport(
  scenario: string,
  attempt = 0,
  computer?: MockComputer,
): Transport {
  let daemon: MockDaemon | null = null;
  let openTimer: ReturnType<typeof setTimeout> | null = null;
  let closeTimer: ReturnType<typeof setTimeout> | null = null;
  let closed = false;

  return {
    kind: "mock",
    connect(handlers) {
      // The loading scenario opens the handshake so cached hosts can paint, but
      // it never answers list_threads, which keeps the skeleton screens up.
      daemon = new MockDaemon(handlers, scenario, attempt, computer);
      openTimer = setTimeout(() => {
        openTimer = null;
        if (closed) return;
        handlers.onOpen();
        // A plausible multipath snapshot so the hosts menu and footer render
        // a real path, RTT and encryption state instead of a placeholder.
        const now = new Date().toISOString();
        const status: TransportStatus = {
          session_id: "mock-session",
          state: "online",
          active: {
            kind: "direct",
            endpoint: "192.168.1.24:47800",
            state: "active",
            rtt_ms: 12,
            encrypted: true,
          },
          candidates: [
            {
              kind: "direct",
              endpoint: "192.168.1.24:47800",
              state: "active",
              rtt_ms: 12,
              encrypted: true,
            },
          ],
          switched: false,
          detail: null,
          updated_at: now,
        };
        handlers.onTransportStatus?.(status);
        if (attempt === 0 && (scenario === "offline" || scenario === "error")) {
          closeTimer = setTimeout(
            () => {
              closeTimer = null;
              if (closed) return;
              handlers.onClose({
                code: 1006,
                reason:
                  scenario === "offline"
                    ? "This device lost its connection."
                    : "The relay dropped the connection.",
                wasClean: false,
              });
            },
            scenario === "offline" ? 1_800 : 1_200,
          );
        }
      }, 220);
    },
    send(data: string | ArrayBuffer | Uint8Array) {
      daemon?.receive(data);
    },
    close() {
      closed = true;
      if (openTimer) clearTimeout(openTimer);
      if (closeTimer) clearTimeout(closeTimer);
      daemon?.dispose();
      daemon = null;
    },
  };
}

export type { TurnStatus };

/**
 * The daemon's merge rules (rein-meter `plan_model_merges`), so the demo
 * behaves like a real machine: ids and names trimmed and not blank,
 * `unknown` never merged, no chains, a model that ran under a row's name
 * joins it, and a row of fewer than two is dissolved. Returns the new
 * merges, or why they were refused.
 */
/** The longest model id or row name the daemon keeps, in code points. */
const MAX_MODEL_ID = 256;

/**
 * The merges as the daemon reports them: the saved ones, plus each model
 * that ran whose id is a row's name and that is in no other row.
 */
export function effectiveModelMerges(
  saved: ReadonlyMap<string, string>,
  ran: ReadonlySet<string>,
): Map<string, string> {
  const merges = new Map(saved);
  for (const name of new Set(saved.values())) {
    if (!saved.has(name) && ran.has(name)) merges.set(name, name);
  }
  return merges;
}

/** The daemon's refusal of a change built from rows that changed since they were shown. */
function changedSince(row: string): string {
  return `the row ${row} changed since it was shown; nothing was changed`;
}

/**
 * The daemon's condition on a merge change, checked before the change itself
 * (rein-meter `check_seen_rows`): why it would refuse a change built from
 * rows that changed since they were shown, or null.
 */
export function checkSeenRows(
  current: ReadonlyMap<string, string>,
  named: readonly string[],
  seen: Partial<Record<string, string[]>>,
): string | null {
  const membersOf = (row: string) =>
    [...current]
      .filter(([, name]) => name === row)
      .map(([model]) => model)
      .sort();
  for (const [rawRow, members] of Object.entries(seen)) {
    const row = trimModelId(rawRow);
    const want = [...new Set((members ?? []).map((model) => trimModelId(model)))].sort();
    // Entry by entry: an id may hold a newline.
    if (!sameIds(membersOf(row), want)) return changedSince(row);
  }
  const rows = new Set(Object.keys(seen).map((row) => trimModelId(row)));
  for (const model of new Set(named.map((id) => trimModelId(id)))) {
    const row = current.get(model);
    if (row !== undefined && !rows.has(row)) return changedSince(row);
  }
  return null;
}

/**
 * The daemon's check after planning a conditional change (rein-meter
 * `check_plan_moves_only_named`): it may move only the models it names,
 * besides a row's namesake leaving as its row dissolves.
 */
export function checkPlanMovesOnlyNamed(
  current: ReadonlyMap<string, string>,
  next: ReadonlyMap<string, string>,
  named: readonly string[],
): string | null {
  const ids = new Set(named.map((id) => trimModelId(id)));
  for (const model of new Set([...current.keys(), ...next.keys()])) {
    const before = current.get(model);
    const after = next.get(model);
    if (before === after || ids.has(model)) continue;
    if (before === model && after === undefined) continue;
    return changedSince(before ?? after ?? model);
  }
  return null;
}

/** Why an id or row name would be refused, as the daemon words it, or null. */
function modelIdProblem(id: string): string | null {
  if (!id) return "a model setting needs a model id";
  if ([...id].length > MAX_MODEL_ID) {
    return `a model id can be at most ${MAX_MODEL_ID} characters`;
  }
  if (id === "unknown") return "turns with no model cannot be merged";
  return null;
}

export function planModelMerges(
  current: ReadonlyMap<string, string>,
  changes: Partial<Record<string, string | null>>,
  ran: ReadonlySet<string>,
): Map<string, string> | string {
  const next = new Map(current);
  for (const [rawModel, rawRow] of Object.entries(changes)) {
    const model = trimModelId(rawModel);
    const modelProblem = modelIdProblem(model);
    if (modelProblem) return modelProblem;
    if (rawRow === null || rawRow === undefined) {
      next.delete(model);
      continue;
    }
    const row = trimModelId(rawRow);
    const rowProblem = modelIdProblem(row);
    if (rowProblem) return rowProblem;
    next.set(model, row);
  }
  for (const name of new Set(next.values())) {
    const own = next.get(name);
    if (own !== undefined && own !== name) {
      return `${name} is already merged into ${own}; take it out of that row first`;
    }
    if (own === undefined && ran.has(name)) next.set(name, name);
  }
  const sizes = new Map<string, number>();
  for (const row of next.values()) sizes.set(row, (sizes.get(row) ?? 0) + 1);
  for (const [model, row] of next) {
    if ((sizes.get(row) ?? 0) < 2) next.delete(model);
  }
  return next;
}

/** Dev only: the projects each mock computer of the dev account has registered (ADR-134). */
function mockComputerProjects(host: string): Project[] {
  const at = (days: number) => new Date(Date.now() - days * 86_400_000).toISOString();
  const project = (id: string, path: string, repo: string | null, days: number): Project => ({
    id,
    host,
    path,
    name: path.split("/").at(-1) ?? path,
    created_at: at(days),
    git: repo !== null,
    ...(repo ? { repo } : {}),
  });
  if (host === "atlas") {
    return [
      project("prj_atlas_infra", "/home/you/code/infra", "github.com/you/infra", 1),
      project("prj_atlas_rein", "/home/you/code/rein", "github.com/you/rein", 9),
    ];
  }
  if (host === "orion") {
    return [
      project("prj_orion_rein", "/Users/you/src/rein", "github.com/you/rein", 4),
      project("prj_orion_site", "/Users/you/src/site", "github.com/you/site", 2),
      project("prj_orion_notes", "/Users/you/notes", null, 6),
    ];
  }
  return [];
}

/** A machine short of memory and disk, with two heavy agents (ADR-140). */
function mockHostLoad(): HostLoad {
  const since = new Date(Date.now() - 12 * 60_000).toISOString();
  return {
    memory: "severe",
    disk: "elevated",
    cpu: "none",
    since: { memory: since, disk: since },
    memory_available_bytes: 640 * 1024 ** 2,
    disk_free_bytes: 7 * 1024 ** 3,
    agents: [
      {
        thread_id: "thr_a",
        harness: "claude_code",
        agent_id: "demo.1",
        memory_bytes: 4.5 * 1024 ** 3,
      },
      { thread_id: "thr_d", harness: "codex", agent_id: "demo.1", memory_bytes: 1.25 * 1024 ** 3 },
    ],
    agents_by: "memory",
  };
}
