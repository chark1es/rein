import { describe, expect, it, vi } from "vitest";
import { optionKey } from "@/components/thread/questionDraft";
import type { HostSummary, ThreadSummary } from "@/gen";
import { fakeIndexedDb } from "@/test/indexedDb";

import { createThreadLog, type StreamTurn, type ThreadLog } from "../projection";
import { indexedDbBackend, memoryBackend } from "./backend";
import {
  CACHE_LIMITS,
  daemonKeyOf,
  type HostSnapshot,
  hostKeyFor,
  jsonBytes,
  savedKeyFor,
  savedLogFrom,
  savedTurnStats,
  ThreadCache,
} from "./threadCache";

const DAY = 24 * 60 * 60 * 1000;

function summary(threadId: string, lastActivity = "2026-12-01T00:00:00.000Z"): ThreadSummary {
  return { thread_id: threadId, last_activity: lastActivity } as ThreadSummary;
}

function turn(id: string, text: string): StreamTurn {
  return {
    id,
    startedAt: "2026-12-01T00:00:00.000Z",
    status: "completed",
    items: [{ kind: "agent_message", id: `${id}-m`, text } as unknown as StreamTurn["items"][0]],
    usage: null,
    changes: null,
  };
}

function log(turns: StreamTurn[], nextSeq = 10): ThreadLog {
  return { ...createThreadLog(), turns, nextSeq, loaded: true };
}

function snapshot(hostKey: string, overrides: Partial<HostSnapshot> = {}): HostSnapshot {
  return {
    hostKey,
    journalId: "jrn_a",
    machineId: null,
    cursor: 42,
    threads: [summary("t1"), summary("t2")],
    threadSeqs: { t1: 40, t2: 41 },
    hosts: [],
    localHostId: "host_a",
    ...overrides,
  };
}

function clock(start = Date.UTC(2026, 11, 6)) {
  let now = start;
  return {
    now: () => now,
    advance: (ms: number) => {
      now += ms;
    },
  };
}

describe("hostKeyFor", () => {
  it("keys a host by its journal, else by its rein-connect machine, never by address", () => {
    expect(hostKeyFor("jrn_a", "m_1")).toBe("journal:jrn_a");
    expect(hostKeyFor(null, "m_1")).toBe("machine:m_1");
    expect(hostKeyFor(null, null)).toBeNull();
  });
});

describe("savedLogFrom", () => {
  it("saves a log read from its newest turns as cut short, so it reloads whole (ADR-229)", () => {
    const whole = savedLogFrom({ ...createThreadLog(), loaded: true });
    const tail = savedLogFrom({ ...createThreadLog(), loaded: true, earlier: 12 });
    expect(whole?.log.truncated).toBe(false);
    expect(tail?.log.truncated).toBe(true);
  });

  it("leaves out sends and approvals still in flight", () => {
    const saved = savedLogFrom({
      ...log([turn("a", "hello")]),
      pending: [{ id: "p", text: "draft", attachments: [], at: "", sending: true }],
      approvals: {
        done: { status: "resolved", decision: "approve" } as ThreadLog["approvals"][string],
        busy: { status: "sending" },
      },
    });
    expect(saved?.log.turns).toHaveLength(1);
    expect(saved?.log).not.toHaveProperty("pending");
    expect(saved?.log.approvals.done?.status).toBe("resolved");
    expect(saved?.log.approvals.busy).toEqual({ status: "pending" });
    expect(saved?.log.truncated).toBe(false);
  });

  it("saves no credential and no raw tool input or output", () => {
    const key = `ghp_${"aB3dE5fG7hJ9kL2mN4pQ".repeat(2)}`;
    const withSecrets: ThreadLog = {
      ...log([
        {
          ...turn("a", `here is my token ${key}`),
          items: [
            {
              kind: "message",
              itemId: "m",
              role: "user",
              text: `use ${key} please`,
              attachments: [],
              streaming: false,
            },
            {
              kind: "tool",
              itemId: "t",
              toolCall: {
                tool_call_id: "call",
                name: "Bash",
                status: "completed",
                summary: `curl -H 'Authorization: Bearer ${key}'`,
                input: { command: `export GITHUB_TOKEN=${key}` },
                output: `token=${key}`,
                started_at: "2026-12-01T00:00:00.000Z",
                completed_at: "2026-12-01T00:00:01.000Z",
              },
            },
            { kind: "system_notice", itemId: "n", message: `check ${key}` },
          ],
        } as StreamTurn,
      ]),
      guestRequests: [{ request_id: "g" } as ThreadLog["guestRequests"][number]],
    };
    const saved = savedLogFrom(withSecrets);
    const json = JSON.stringify(saved?.log);
    expect(json).not.toContain(key);
    const [message, tool, notice] = saved?.log.turns[0]?.items ?? [];
    expect(message).toMatchObject({ kind: "message", text: "use [redacted] please" });
    expect(notice).toMatchObject({ kind: "system_notice", message: "check [redacted]" });
    // A shell tool's summary is its command line: only name and status stay.
    expect(tool).toMatchObject({
      kind: "tool",
      toolCall: { name: "Bash", status: "completed", summary: "", input: null, output: null },
    });
    expect(saved?.log.guestRequests).toEqual([]);
  });

  it("saves a secret card as its label and state only, even mid-stream (ADR-151)", () => {
    // Agent-written text the daemon already redacted, plus what a card holds.
    const reason = ["the", "deploy", "script"].join(" ");
    const saved = savedLogFrom(
      log([
        {
          ...turn("a", ""),
          status: "running",
          items: [
            {
              kind: "message",
              itemId: "m",
              role: "assistant",
              text: "the key is [redacted] and",
              attachments: [],
              streaming: true,
            },
            {
              kind: "secret_request",
              itemId: "secret:sr_1",
              status: "pending",
              request: {
                request_id: "sr_1",
                label: "Deploy token",
                reason,
                url: "https://example.com/tokens",
                fields: [
                  { name: "value", label: "Paste it here", placeholder: "ghp_…", secret: true },
                ],
                delivery: "file",
                created_at: "2026-12-01T00:00:00.000Z",
                expires_at: "2026-12-01T00:10:00.000Z",
              },
            },
          ],
        } as StreamTurn,
      ]),
    );
    const [message, card] = saved?.log.turns[0]?.items ?? [];
    expect(message).toMatchObject({ text: "the key is [redacted] and" });
    expect(card).toEqual({
      kind: "secret_request",
      itemId: "secret:sr_1",
      status: "pending",
      request: {
        request_id: "sr_1",
        label: "Deploy token",
        reason: "",
        fields: [],
        delivery: "file",
        created_at: "2026-12-01T00:00:00.000Z",
        expires_at: "2026-12-01T00:10:00.000Z",
      },
    });
    const json = JSON.stringify(saved?.log);
    expect(json).not.toContain(reason);
    expect(json).not.toContain("example.com");
    expect(json).not.toContain("Paste it here");
  });

  it("saves no MCP App: not its arguments, result or private metadata", () => {
    const key = `sk-${"Zq8Wv2Lp".repeat(4)}`;
    const saved = savedLogFrom(
      log([
        {
          ...turn("a", ""),
          items: [
            {
              kind: "tool",
              itemId: "t",
              toolCall: {
                tool_call_id: "call",
                name: "mcp__rein__crm__show_account",
                status: "completed",
                summary: "",
                input: null,
                output: null,
                started_at: "2026-12-01T00:00:00.000Z",
                completed_at: "2026-12-01T00:00:01.000Z",
                mcp_app: {
                  server: "crm",
                  server_id: "srv_crm",
                  tool: "show_account",
                  resource_uri: "ui://crm/account.html",
                  arguments: { account: "acme-private-account", api_key: key },
                  result: {
                    content: [{ type: "text", text: "balance 1,234,567" }],
                    structuredContent: { ssn: "078-05-1120" },
                    _meta: { session: key },
                  },
                },
              },
            },
          ],
        } as StreamTurn,
      ]),
    );
    const json = JSON.stringify(saved?.log);
    for (const secret of [key, "acme-private-account", "1,234,567", "078-05-1120", "ui://crm"]) {
      expect(json).not.toContain(secret);
    }
    const [tool] = saved?.log.turns[0]?.items ?? [];
    expect(tool?.kind === "tool" && "mcp_app" in tool.toolCall).toBe(false);
  });

  it("keeps a file tool's path, and no summary for any other tool", () => {
    const call = (name: string, summary: string) =>
      ({
        kind: "tool",
        itemId: name,
        toolCall: {
          tool_call_id: name,
          name,
          status: "completed",
          summary,
          input: null,
          output: null,
          started_at: "2026-12-01T00:00:00.000Z",
          completed_at: null,
        },
      }) as StreamTurn["items"][number];
    const saved = savedLogFrom(
      log([
        {
          ...turn("a", ""),
          items: [
            call("Read", "src/main.rs"),
            call("grep", "TODO"),
            // Only named like a file tool: summarised from any input field.
            call("mcp__notes__read", "my private search"),
            call("shell", "rm -rf build && make"),
            call("powershell", "Get-ChildItem"),
            call("WebFetch", "https://example.com/?q=1"),
            call("mcp__linear__create_issue", "Fix the login page"),
          ],
        } as StreamTurn,
      ]),
    );
    const summaries = (saved?.log.turns[0]?.items ?? []).map((item) =>
      item.kind === "tool" ? item.toolCall.summary : null,
    );
    expect(summaries).toEqual(["src/main.rs", "TODO", "", "", "", "", ""]);
  });

  it("saves no command approval prompt and redacts paths and option labels", () => {
    const key = `ghp_${"aB3dE5fG7hJ9kL2mN4pQ".repeat(2)}`;
    const approval = (approvalKind: string, prompt: string) =>
      ({
        kind: "approval",
        itemId: approvalKind,
        approvalId: approvalKind,
        approvalKind,
        prompt,
        options: [{ id: "allow", label: `Always allow curl -H "Bearer ${key}"` }],
      }) as StreamTurn["items"][number];
    const saved = savedLogFrom(
      log([
        {
          ...turn("a", ""),
          items: [
            approval("command", "rm -rf build && make deploy"),
            approval("permission", "Fetch https://example.com/?token=1"),
            approval("question", "Which branch?"),
          ],
          changes: {
            thread_id: "t",
            turn_id: "a",
            files: [
              {
                path: `config/${key}.env`,
                added: 1,
                removed: 0,
                before_etag: null,
                after_etag: null,
              },
            ],
            complete: true,
            note: null,
          },
        } as StreamTurn,
      ]),
    );
    const items = saved?.log.turns[0]?.items ?? [];
    const prompts = items.map((item) => (item.kind === "approval" ? item.prompt : null));
    expect(prompts).toEqual(["", "", "Which branch?"]);
    // Kind and options stay, without the credential in a label.
    expect(items[0]).toMatchObject({ approvalKind: "command" });
    expect(JSON.stringify(saved?.log)).not.toContain(key);
    expect(saved?.log.turns[0]?.changes?.files[0]?.path).toBe("config/[redacted].env");
  });

  it("keeps a saved question's suggestion ids, so masked labels still answer apart", async () => {
    const key = `ghp_${"aB3dE5fG7hJ9kL2mN4pQ".repeat(2)}`;
    const question = {
      kind: "approval",
      itemId: "q",
      approvalId: "q",
      approvalKind: "question",
      prompt: "Which key?",
      options: [],
      questions: [
        {
          id: "q1",
          header: null,
          question: "Which key?",
          options: [
            { id: "q1.o1", label: `use ${key}`, description: null },
            { id: "q1.o2", label: `rotate ${key}`, description: `then ${key}` },
          ],
          multi_select: false,
        },
      ],
      answers: [[`use ${key}`]],
    } as unknown as StreamTurn["items"][number];
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    await cache.saveLogs("journal:jrn_a", [
      { threadId: "t1", log: log([{ ...turn("a", ""), items: [question] }]) },
    ]);

    const saved = await cache.loadLog("journal:jrn_a", "t1");
    expect(JSON.stringify(saved)).not.toContain(key);
    const item = saved?.turns[0]?.items[0];
    const options = item?.kind === "approval" ? (item.questions?.[0]?.options ?? []) : [];
    expect(options.map((option) => option.label)).toEqual(["use [redacted]", "rotate [redacted]"]);
    expect(options.map(optionKey)).toEqual(["q1.o1", "q1.o2"]);
  });

  it("redacts a summary's workspace path, project path and branch", async () => {
    const key = `sk-ant-${"aB3dE5fG7hJ9kL2mN4pQ".repeat(2)}`;
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost(
      "machine:m_1",
      snapshot("journal:jrn_a", {
        threads: [
          {
            ...summary("t1"),
            workspace_path: `/home/me/${key}/repo`,
            project_path: `/home/me/${key}`,
            branch: `fix/${key}`,
          } as ThreadSummary,
        ],
        threadSeqs: { t1: 1 },
      }),
    );
    const saved = (await cache.loadTarget("machine:m_1"))?.threads[0];
    expect(saved?.workspace_path).toBe("/home/me/[redacted]/repo");
    expect(saved?.project_path).toBe("/home/me/[redacted]");
    expect(saved?.branch).toBe("fix/[redacted]");
  });

  it("keeps a suggested next prompt in memory but never saves it", async () => {
    const cache = new ThreadCache(memoryBackend());
    const live = {
      ...summary("t1"),
      suggested_prompt: { text: "Now run the tests", turn_id: "turn_1" },
    } as ThreadSummary;
    await cache.saveHost(
      "machine:m_1",
      snapshot("journal:jrn_a", { threads: [live], threadSeqs: { t1: 1 } }),
    );
    // The live summary the store holds keeps its suggestion.
    expect(live.suggested_prompt?.text).toBe("Now run the tests");
    const saved = await cache.loadTarget("machine:m_1");
    expect(saved?.threads[0]?.thread_id).toBe("t1");
    expect(saved?.threads[0]).not.toHaveProperty("suggested_prompt");
    expect(JSON.stringify(saved)).not.toContain("Now run the tests");
  });

  it("keeps no task wait label, attachment id, file etag or host route", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost(
      "machine:m_1",
      snapshot("journal:jrn_a", {
        threads: [
          {
            ...summary("t1"),
            waits: [
              {
                kind: "task",
                task_id: "bg1",
                task: "shell",
                label: "deploy with my token",
                until: null,
              },
              { kind: "pull_request", repository: "acme/widgets", number: 7 },
            ],
          } as unknown as ThreadSummary,
        ],
        threadSeqs: { t1: 1 },
        hosts: [
          {
            host_id: "h",
            name: "atlas",
            platform: "linux",
            online: true,
            last_seen: "2026-12-01T00:00:00.000Z",
            harnesses: [],
            latency_ms: 12,
            path: "direct",
            enabled: true,
          } as HostSummary,
        ],
      }),
    );
    const saved = await cache.loadTarget("machine:m_1");
    expect(saved?.threads[0]?.waits).toEqual([
      { kind: "task", task_id: "bg1", task: "shell", label: null, until: null },
      { kind: "pull_request", repository: "acme/widgets", number: 7 },
    ]);
    expect(saved?.hosts[0]).toMatchObject({ name: "atlas", latency_ms: null, path: null });

    const logged = savedLogFrom(
      log([
        {
          ...turn("a", ""),
          items: [
            {
              kind: "message",
              itemId: "m",
              role: "user",
              text: "see attached",
              attachments: [
                {
                  id: "att_1",
                  name: "notes.txt",
                  mime: "text/plain",
                  size: 4,
                  local_path: "/tmp/n",
                },
              ],
              streaming: false,
            },
          ],
          changes: {
            thread_id: "t",
            turn_id: "a",
            files: [
              { path: "src/a.rs", added: 1, removed: 0, before_etag: "e1", after_etag: "e2" },
            ],
            complete: true,
            note: null,
          },
        } as StreamTurn,
      ]),
    );
    const message = logged?.log.turns[0]?.items[0];
    expect(message?.kind === "message" && message.attachments[0]).toMatchObject({
      id: "",
      name: "notes.txt",
    });
    expect(logged?.log.turns[0]?.changes?.files[0]).toMatchObject({
      path: "src/a.rs",
      before_etag: null,
      after_etag: null,
    });
  });

  it("saves a list without a credential in a title", async () => {
    const key = `sk-ant-${"aB3dE5fG7hJ9kL2mN4pQ".repeat(2)}`;
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost(
      "machine:m_1",
      snapshot("journal:jrn_a", {
        threads: [{ ...summary("t1"), title: `deploy with ${key}` } as ThreadSummary],
        threadSeqs: { t1: 1 },
      }),
    );
    const saved = await cache.loadTarget("machine:m_1");
    expect(saved?.threads[0]?.title).toBe("deploy with [redacted]");
  });

  it("keeps the newest turns that fit and says it trimmed", () => {
    const turns = Array.from({ length: 10 }, (_, index) => turn(`t${index}`, "x".repeat(1_000)));
    const budget = jsonBytes(turn("t0", "x".repeat(1_000))) * 3 + 400;
    const saved = savedLogFrom(log(turns, 99), budget);
    expect(saved).not.toBeNull();
    expect(saved?.bytes).toBeLessThanOrEqual(budget);
    expect(saved?.log.truncated).toBe(true);
    expect(saved?.log.nextSeq).toBe(99);
    expect(saved?.log.turns.map((kept) => kept.id)).toEqual(["t7", "t8", "t9"]);
  });

  it("counts exactly the bytes it saves, whole or trimmed", () => {
    const turns = Array.from({ length: 6 }, (_, index) => turn(`t${index}`, "y".repeat(300)));
    const whole = savedLogFrom(log(turns));
    expect(whole?.bytes).toBe(jsonBytes(whole?.log));
    const trimmed = savedLogFrom(log(turns), jsonBytes(whole?.log) - 10);
    expect(trimmed?.log.truncated).toBe(true);
    expect(trimmed?.bytes).toBe(jsonBytes(trimmed?.log));
  });

  it("redacts only the turns that changed since the last save", () => {
    const turns = Array.from({ length: 200 }, (_, index) => turn(`t${index}`, "z".repeat(100)));
    savedLogFrom(log(turns));
    const before = savedTurnStats.redacted;
    // A streamed token replaces the newest turn only (copy-on-write).
    const streamed = [...turns.slice(0, -1), turn("t199", "z".repeat(101))];
    const saved = savedLogFrom(log(streamed));
    expect(savedTurnStats.redacted - before).toBe(1);
    expect(saved?.log.turns).toHaveLength(200);
    expect(saved?.bytes).toBe(jsonBytes(saved?.log));
  });

  it("saves nothing when the newest turn alone is over the budget", () => {
    expect(savedLogFrom(log([turn("big", "x".repeat(5_000))]), 1_000)).toBeNull();
  });
});

describe("ThreadCache", () => {
  it("saves a host's list and cursor and finds it again through its target", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", snapshot("journal:jrn_a", { machineId: "m_1" }));

    const saved = await cache.loadTarget("machine:m_1");
    expect(saved).toMatchObject({
      hostKey: "journal:jrn_a",
      journalId: "jrn_a",
      machineId: "m_1",
      cursor: 42,
      threadSeqs: { t1: 40, t2: 41 },
      localHostId: "host_a",
      logIds: [],
    });
    expect(saved?.threads.map((thread) => thread.thread_id)).toEqual(["t1", "t2"]);
    expect(await cache.loadTarget("local")).toBeNull();
  });

  it("keeps only the most recently active summaries", async () => {
    const cache = new ThreadCache(memoryBackend(), Date.now, { ...CACHE_LIMITS, listThreads: 2 });
    await cache.saveHost(
      "local",
      snapshot("journal:jrn_a", {
        threads: [
          summary("old", "2026-01-01T00:00:00.000Z"),
          summary("new", "2026-12-01T00:00:00.000Z"),
          summary("mid", "2026-06-01T00:00:00.000Z"),
        ],
        threadSeqs: { old: 1, new: 3, mid: 2 },
      }),
    );
    const saved = await cache.loadHost("journal:jrn_a");
    expect(saved?.threads.map((thread) => thread.thread_id)).toEqual(["new", "mid"]);
    expect(saved?.threadSeqs).toEqual({ new: 3, mid: 2 });
  });

  it("saves and reads a thread's log", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")], 12) }]);

    const saved = await cache.loadLog("journal:jrn_a", "t1");
    expect(saved?.nextSeq).toBe(12);
    expect(saved?.turns.map((kept) => kept.id)).toEqual(["a"]);
    expect((await cache.loadHost("journal:jrn_a"))?.logIds).toEqual(["t1"]);
    // Another host's key never reads it.
    expect(await cache.loadLog("journal:jrn_b", "t1")).toBeNull();
  });

  it("keeps the most recently used logs per host", async () => {
    const time = clock();
    const cache = new ThreadCache(memoryBackend(), time.now, { ...CACHE_LIMITS, logsPerHost: 2 });
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    for (const id of ["one", "two", "three"]) {
      time.advance(1_000);
      await cache.saveLogs("journal:jrn_a", [{ threadId: id, log: log([turn(id, id)]) }]);
    }
    // The third save already pushed "one" out. Opening "two" again leaves
    // "three" as the least recently used when "four" arrives.
    time.advance(1_000);
    expect(await cache.loadLog("journal:jrn_a", "two")).not.toBeNull();
    time.advance(1_000);
    await cache.saveLogs("journal:jrn_a", [{ threadId: "four", log: log([turn("4", "4")]) }]);

    expect((await cache.loadHost("journal:jrn_a"))?.logIds.sort()).toEqual(["four", "two"]);
    expect(await cache.loadLog("journal:jrn_a", "one")).toBeNull();
    expect(await cache.loadLog("journal:jrn_a", "three")).toBeNull();
  });

  it("evicts the least recently used logs across hosts past the total budget", async () => {
    const time = clock();
    const one = log([turn("a", "x".repeat(2_000))]);
    const size = jsonBytes(savedLogFrom(one)?.log);
    const backend = memoryBackend();
    const listBytes = jsonBytes({
      key: "journal:jrn_a",
      threads: [summary("t1"), summary("t2")],
      threadSeqs: { t1: 40, t2: 41 },
      hosts: [],
      localHostId: "host_a",
    });
    const cache = new ThreadCache(backend, time.now, {
      ...CACHE_LIMITS,
      totalBytes: listBytes * 2 + size * 2 + 10,
    });
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    await cache.saveHost("paired", snapshot("journal:jrn_b"));
    time.advance(1);
    await cache.saveLogs("journal:jrn_a", [{ threadId: "oldest", log: one }]);
    time.advance(1);
    await cache.saveLogs("journal:jrn_b", [{ threadId: "middle", log: one }]);
    time.advance(1);
    await cache.saveLogs("journal:jrn_a", [{ threadId: "newest", log: one }]);

    expect(await cache.loadLog("journal:jrn_a", "oldest")).toBeNull();
    expect(await cache.loadLog("journal:jrn_b", "middle")).not.toBeNull();
    expect(await cache.loadLog("journal:jrn_a", "newest")).not.toBeNull();
  });

  it("keeps a host's list within its byte budget, most recently active first", async () => {
    const threads = Array.from({ length: 200 }, (_, index) =>
      summary(
        `t${index}`,
        `2026-12-01T00:00:${String(index % 60).padStart(2, "0")}.${String(index).padStart(3, "0")}Z`,
      ),
    );
    const one = jsonBytes(threads[0]);
    const cache = new ThreadCache(memoryBackend(), Date.now, {
      ...CACHE_LIMITS,
      listBytes: one * 50,
    });
    await cache.saveHost("local", snapshot("journal:jrn_a", { threads, threadSeqs: {} }));
    const saved = await cache.loadHost("journal:jrn_a");
    const kept = saved?.threads ?? [];
    expect(kept.length).toBeGreaterThan(0);
    expect(kept.length).toBeLessThan(50);
    expect(jsonBytes({ threads: kept })).toBeLessThanOrEqual(one * 50);
    // What stays is the most recently active.
    const newest = [...threads]
      .sort((left, right) => right.last_activity.localeCompare(left.last_activity))
      .slice(0, kept.length)
      .map((thread) => thread.thread_id);
    expect(kept.map((thread) => thread.thread_id)).toEqual(newest);
  });

  it("drops the least recently used hosts when lists alone pass the total budget", async () => {
    const time = clock();
    const list = snapshot("journal:jrn_a");
    const listBytes = jsonBytes({
      key: "journal:jrn_a",
      threads: list.threads,
      threadSeqs: list.threadSeqs,
      hosts: [],
      localHostId: "host_a",
    });
    const cache = new ThreadCache(memoryBackend(), time.now, {
      ...CACHE_LIMITS,
      totalBytes: listBytes * 2 + 10,
    });
    for (const name of ["a", "b", "c"]) {
      time.advance(1_000);
      await cache.saveHost(`machine:${name}`, snapshot(`journal:jrn_${name}`));
    }
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:a")).toBeNull();
    expect(await cache.loadHost("journal:jrn_b")).not.toBeNull();
    expect(await cache.loadHost("journal:jrn_c")).not.toBeNull();
  });

  it("drops hosts and logs older than the age limit", async () => {
    const time = clock();
    const cache = new ThreadCache(memoryBackend(), time.now);
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")]) }]);

    time.advance(29 * DAY);
    expect(await cache.loadTarget("local")).not.toBeNull();
    time.advance(2 * DAY);
    expect(await cache.loadLog("journal:jrn_a", "t1")).toBeNull();
    expect(await cache.loadTarget("local")).toBeNull();
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
  });

  it("forgets everything on sign-out", async () => {
    const backend = memoryBackend();
    const cache = new ThreadCache(backend);
    await cache.saveHost("machine:m_1", snapshot("journal:jrn_a", { machineId: "m_1" }));
    await cache.saveHost("local", snapshot("journal:jrn_b"));
    await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")]) }]);

    await cache.clearAll();
    for (const store of ["hosts", "lists", "logs"] as const) {
      expect(await backend.getAll(store)).toEqual([]);
    }
    // Only the name of the new generation, which other tabs' writes are checked against.
    expect(await backend.getAll("targets")).toEqual([
      { key: "generation", id: expect.any(String), at: expect.any(Number) },
    ]);
  });

  describe("a sign-out in another tab while this one writes", () => {
    /** This tab, whose first step is overtaken by the other tab's sign-out. */
    const overtaken = async () => {
      const idb = fakeIndexedDb();
      const open = () => indexedDbBackend(idb.factory) ?? memoryBackend();
      const other = new ThreadCache(open());
      const backend = open();
      let leaving = false;
      const cache = new ThreadCache({
        ...backend,
        get: async (store, key) => {
          const row = await backend.get(store, key);
          if (leaving && store === "hosts") {
            leaving = false;
            await other.clearAll();
          }
          return row as never;
        },
        change: async (...asked) => {
          if (leaving) {
            leaving = false;
            await other.clearAll();
          }
          return backend.change(...asked);
        },
      });
      await cache.saveHost("machine:m_1", snapshot("journal:jrn_a", { machineId: "m_1" }));
      await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")]) }]);
      leaving = true;
      const rows = () =>
        ["hosts", "lists", "logs"].flatMap((store) => [
          ...(idb.rows("rein-thread-cache", store)?.keys() ?? []),
        ]);
      return { cache, other, rows };
    };
    // Each has begun when the sign-out lands.
    const writes: Array<[string, (cache: ThreadCache) => Promise<unknown>]> = [
      ["a list", (cache) => cache.saveHost("machine:m_1", snapshot("journal:jrn_a"))],
      ["a cursor", (cache) => cache.saveCursor("journal:jrn_a", 99)],
      [
        "an open thread",
        (cache) =>
          cache.saveLogs("journal:jrn_a", [{ threadId: "t2", log: log([turn("b", "late")]) }]),
      ],
      ["the use of a thread", (cache) => cache.loadLog("journal:jrn_a", "t1")],
    ];

    it.each(writes)("keeps nothing of %s", async (_what, write) => {
      const { cache, other, rows } = await overtaken();
      await write(cache);
      expect(rows()).toEqual([]);
      expect(await other.loadTarget("machine:m_1")).toBeNull();
      // Nor of what this tab writes later; the other one goes on.
      await cache.saveHost("machine:m_1", snapshot("journal:jrn_a"));
      expect(rows()).toEqual([]);
      await other.saveHost("machine:m_2", snapshot("journal:jrn_b"));
      expect(await other.loadTarget("machine:m_2")).not.toBeNull();
    });
  });

  describe("a computer removed in another tab while this one is connected to it", () => {
    const tabs = () => {
      const idb = fakeIndexedDb();
      const open = () => new ThreadCache(indexedDbBackend(idb.factory) ?? memoryBackend());
      return { here: open(), there: open() };
    };
    const saved = snapshot("journal:jrn_a", { machineId: "m_1" });
    const opened = [{ threadId: "t1", log: log([turn("a", "hi")]) }];

    it.each([
      ["with something saved", true],
      ["before anything was saved", false],
    ])("is not saved again, %s", async (_when, first) => {
      const { here, there } = tabs();
      const pass = here.reach("machine:m_1", "journal:jrn_a");
      const other = here.reach("machine:m_2", "journal:jrn_b");
      await pass();
      if (first) await here.saveHost("machine:m_1", saved, pass);
      await there.clearTarget("machine:m_1");

      expect(await here.saveHost("machine:m_1", saved, pass)).toBe(false);
      expect(await here.saveCursor("journal:jrn_a", 99, pass)).toBe(false);
      expect(await here.saveLogs("journal:jrn_a", opened, pass)).toBe(false);
      // Nor after a reconnect, which the person did not ask for.
      const again = here.reach("machine:m_1", "journal:jrn_a");
      expect(await here.saveHost("machine:m_1", saved, again)).toBe(false);
      expect(await there.loadHost("journal:jrn_a")).toBeNull();
      expect(await there.loadTarget("machine:m_1")).toBeNull();
      expect(await here.saveHost("machine:m_2", snapshot("journal:jrn_b"), other)).toBe(true);
    });

    it("stays when it is added again while the first tab still clears up", async () => {
      const { here, there } = tabs();
      await there.saveHost("machine:m_1", saved);
      await there.saveLogs("journal:jrn_a", opened);
      // The images go after the threads, and that takes a while.
      there.onForgotten = async () => {
        const pass = here.reach("machine:m_1", "journal:jrn_a");
        await here.saveHost("machine:m_1", saved, pass);
        await here.saveLogs("journal:jrn_a", opened, pass);
      };
      await there.clearTarget("machine:m_1");
      expect(await here.loadTarget("machine:m_1")).not.toBeNull();
      expect(await here.loadLog("journal:jrn_a", "t1")).not.toBeNull();
    });

    it("is not saved by an old hello whose generation could only be read later", async () => {
      const idb = fakeIndexedDb();
      const open = () => indexedDbBackend(idb.factory) ?? memoryBackend();
      const there = new ThreadCache(open());
      const backend = open();
      let refuses = true;
      const here = new ThreadCache({
        ...backend,
        getAll: async (store) => {
          if (refuses) throw new Error("blocked");
          return backend.getAll(store);
        },
      });
      const pass = here.reach("machine:m_1", "journal:jrn_a");
      await expect(pass()).rejects.toThrow();
      await there.clearTarget("machine:m_1");
      refuses = false;
      expect(await here.saveHost("machine:m_1", saved, pass)).toBe(false);
      // A new hello is a new connection.
      const again = here.reach("machine:m_1", "journal:jrn_a");
      expect(await here.saveHost("machine:m_1", saved, again)).toBe(true);
    });

    it("does not count an old question about the account, read again after a sign-out", async () => {
      const idb = fakeIndexedDb();
      const open = () => indexedDbBackend(idb.factory) ?? memoryBackend();
      const there = new ThreadCache(open());
      const backend = open();
      let refuses = true;
      const here = new ThreadCache({
        ...backend,
        get: async (store, key) => {
          if (refuses) throw new Error("blocked");
          return (await backend.get(store, key)) as never;
        },
      });
      const asked = here.account();
      await expect(asked()).rejects.toThrow();
      await there.clearAll();
      await there.saveHost("machine:m_1", saved);
      refuses = false;
      // The old account's list, without the next one's computer.
      await here.keepMachines(new Set(), asked);
      expect(await there.loadTarget("machine:m_1")).not.toBeNull();
    });

    it("leaves no thread behind that two tabs saved at once", async () => {
      const idb = fakeIndexedDb();
      const open = () => new ThreadCache(indexedDbBackend(idb.factory) ?? memoryBackend());
      const [here, there] = [open(), open()];
      await here.saveHost("machine:m_1", saved);
      await there.loadHost("journal:jrn_a");
      const own = [{ threadId: "t2", log: log([turn("b", "there")]) }];
      await Promise.all([
        here.saveLogs("journal:jrn_a", opened),
        there.saveLogs("journal:jrn_a", own),
        there.loadLog("journal:jrn_a", "t1"),
      ]);
      expect((await here.loadHost("journal:jrn_a"))?.logIds.sort()).toEqual(["t1", "t2"]);
      await here.clearTarget("machine:m_1");
      expect([...(idb.rows("rein-thread-cache", "logs")?.keys() ?? [])]).toEqual([]);
    });

    it("keeps a cursor with the list it is of", async () => {
      const { here, there } = tabs();
      await here.saveHost("machine:m_1", snapshot("journal:jrn_a", { cursor: 50 }));
      // The other one is behind, and saves what it has.
      await there.saveHost("machine:m_1", snapshot("journal:jrn_a", { cursor: 10 }));
      expect(await here.saveCursor("journal:jrn_a", 60)).toBe(true);
      expect((await here.loadHost("journal:jrn_a"))?.cursor).toBe(10);
      await there.saveCursor("journal:jrn_a", 20);
      expect((await here.loadHost("journal:jrn_a"))?.cursor).toBe(20);
    });

    it("keeps a cursor with the run that issued it (ADR-325)", async () => {
      const { here } = tabs();
      await here.saveHost(
        "machine:m_1",
        snapshot("journal:jrn_a", { cursor: 50, bootId: "boot_A" }),
      );
      expect((await here.loadHost("journal:jrn_a"))?.bootId).toBe("boot_A");
      await here.saveCursor("journal:jrn_a", 60, undefined, "boot_B");
      expect(await here.loadHost("journal:jrn_a")).toMatchObject({ cursor: 60, bootId: "boot_B" });
    });

    it("is saved again by both once both know it left the account, and it is back", async () => {
      const { here, there } = tabs();
      await here.reach("machine:m_1", "journal:jrn_a")();
      await there.reach("machine:m_1", "journal:jrn_a")();
      await there.keepMachines(new Set());
      await here.keepMachines(new Set());
      for (const tab of [there, here]) {
        const pass = tab.reach("machine:m_1", "journal:jrn_a");
        expect(await tab.saveHost("machine:m_1", saved, pass)).toBe(true);
      }
    });

    it("goes on being saved when its copy was only deleted, not forgotten", async () => {
      const { here, there } = tabs();
      const pass = here.reach("machine:m_1", "journal:jrn_a");
      await here.saveHost("machine:m_1", saved, pass);
      await there.leaveTargets((target) => target === "machine:m_1");
      expect(await there.loadTarget("machine:m_1")).toBeNull();
      expect(await here.saveHost("machine:m_1", saved, pass)).toBe(true);
    });
  });

  it("forgets a machine that left the account and keeps the others", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", snapshot("journal:jrn_a", { machineId: "m_1" }));
    await cache.saveHost("machine:m_2", snapshot("journal:jrn_b", { machineId: "m_2" }));
    await cache.saveHost(null, snapshot("journal:jrn_c"));

    await cache.keepMachines(new Set(["m_2"]));
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:m_2")).not.toBeNull();
    // A daemon reached without rein-connect is not an account's machine.
    expect(await cache.loadHost("journal:jrn_c")).not.toBeNull();
  });

  it("keeps a paired daemon signed in to another account through every machine-list refresh", async () => {
    const cache = new ThreadCache(memoryBackend());
    // The daemon reports its own account's machine id, which this account
    // never lists.
    await cache.saveHost("paired:key_a", snapshot("journal:jrn_p", { machineId: "m_elsewhere" }));
    for (let refresh = 0; refresh < 3; refresh += 1) {
      await cache.keepMachines(new Set(["m_mine"]));
    }
    expect((await cache.loadTarget("paired:key_a"))?.hostKey).toBe("journal:jrn_p");
  });

  it("keeps an older daemon reached by address whose host is named like a machine", async () => {
    const cache = new ThreadCache(memoryBackend());
    // It names no journal, only the machine of an account that is not this one.
    const pass = cache.reach(null, "machine:m_elsewhere");
    await cache.saveHost(null, snapshot("machine:m_elsewhere"), pass);
    await cache.keepMachines(new Set(["m_mine"]));
    expect(await cache.loadHost("machine:m_elsewhere")).not.toBeNull();
    expect(await cache.saveHost(null, snapshot("machine:m_elsewhere"), pass)).toBe(true);
  });

  it("keeps a host another target still points at when its machine leaves", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", snapshot("journal:jrn_a", { machineId: "m_1" }));
    await cache.saveHost("paired:key_a", snapshot("journal:jrn_a", { machineId: "m_1" }));
    await cache.keepMachines(new Set());
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect((await cache.loadTarget("paired:key_a"))?.hostKey).toBe("journal:jrn_a");
  });

  it("forgets the host a refused target pointed at", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("paired", snapshot("journal:jrn_a"));
    await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")]) }]);

    await cache.clearTarget("paired");
    expect(await cache.loadTarget("paired")).toBeNull();
    expect(await cache.loadLog("journal:jrn_a", "t1")).toBeNull();
  });

  it("round-trips through IndexedDB", async () => {
    const idb = fakeIndexedDb();
    const backend = indexedDbBackend(idb.factory);
    expect(backend).not.toBeNull();
    const cache = new ThreadCache(backend ?? memoryBackend());
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")], 7) }]);

    expect((await cache.loadTarget("local"))?.cursor).toBe(42);
    expect((await cache.loadLog("journal:jrn_a", "t1"))?.nextSeq).toBe(7);
    expect(idb.rows("rein-thread-cache", "logs")?.size).toBe(1);
  });

  it("treats storage that refuses writes as nothing saved", async () => {
    const idb = fakeIndexedDb();
    const cache = new ThreadCache(indexedDbBackend(idb.factory) ?? memoryBackend());
    await cache.saveHost("local", snapshot("journal:jrn_a"));
    idb.failWrites("rein-thread-cache", "logs");
    await expect(
      cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: log([turn("a", "hi")]) }]),
    ).rejects.toThrow();
    // The queue keeps working after a failure.
    expect((await cache.loadTarget("local"))?.hostKey).toBe("journal:jrn_a");
  });

  it("never needs IndexedDB to exist", () => {
    expect(indexedDbBackend(undefined)).toBeNull();
  });
});

describe("saving a list", () => {
  /** Summaries `JSON.stringify` was handed, one by one or inside a list. */
  function summaryEncodes(calls: unknown[][]): number {
    let count = 0;
    for (const [value] of calls) {
      if (value === null || typeof value !== "object") continue;
      if ("thread_id" in value) count += 1;
      const threads = (value as { threads?: unknown }).threads;
      if (Array.isArray(threads)) count += threads.length;
    }
    return count;
  }

  it("encodes each summary once, and then only the summaries that changed", async () => {
    const threads = Array.from({ length: 100 }, (_, index) =>
      summary(`t${index}`, `2026-12-01T00:00:${String(index % 60).padStart(2, "0")}.000Z`),
    );
    const backend = memoryBackend();
    const cache = new ThreadCache(backend);
    const stringify = vi.spyOn(JSON, "stringify");
    try {
      await cache.saveHost("local", snapshot("journal:jrn_a", { threads, threadSeqs: {} }));
      expect(summaryEncodes(stringify.mock.calls)).toBe(100);

      stringify.mockClear();
      const changed = threads.map((thread, index) =>
        index === 7 ? { ...thread, title: "renamed" } : thread,
      );
      await cache.saveHost(
        "local",
        snapshot("journal:jrn_a", { threads: changed, threadSeqs: {} }),
      );
      expect(summaryEncodes(stringify.mock.calls)).toBe(1);
    } finally {
      stringify.mockRestore();
    }
    // The size kept for the budget is still the list's exact size.
    const row = await backend.get<{ key: string; listBytes: number }>("hosts", "journal:jrn_a");
    const list = await backend.get<{ key: string }>("lists", "journal:jrn_a");
    expect(row?.listBytes).toBe(jsonBytes(list));
  });

  it("sizes a list cut to its budget exactly", async () => {
    const threads = Array.from({ length: 80 }, (_, index) =>
      summary(`t${index}`, `2026-12-01T00:00:${String(index % 60).padStart(2, "0")}.000Z`),
    );
    const backend = memoryBackend();
    const cache = new ThreadCache(backend, Date.now, {
      ...CACHE_LIMITS,
      listBytes: jsonBytes(threads[0]) * 20,
    });
    await cache.saveHost(
      "local",
      snapshot("journal:jrn_a", { threads, threadSeqs: { t3: 9, t70: 4 } }),
    );
    const row = await backend.get<{ key: string; listBytes: number }>("hosts", "journal:jrn_a");
    const list = await backend.get<{ key: string; threads: unknown[] }>("lists", "journal:jrn_a");
    expect(list?.threads.length).toBeGreaterThan(0);
    expect(list?.threads.length).toBeLessThan(20);
    expect(row?.listBytes).toBe(jsonBytes(list));
    expect(row?.listBytes).toBeLessThanOrEqual(jsonBytes(threads[0]) * 20);
  });
});

describe("whose a saved host is (ADR-323)", () => {
  const SAME = "journal:jrn_image";
  const rowsIn = async (backend: ReturnType<typeof memoryBackend>) => ({
    hosts: (await backend.getAll("hosts")).map(({ key }) => key),
    lists: (await backend.getAll("lists")).length,
    logs: (await backend.getAll("logs")).length,
  });
  const titles = (saved: { threads: ThreadSummary[] } | null) =>
    saved?.threads.map(({ thread_id }) => thread_id) ?? null;

  it("keeps two computers restored from one disk apart, and forgets one of them", async () => {
    const cache = new ThreadCache(memoryBackend());
    const [a, b] = ["machine:a", "machine:b"].map((owner) => savedKeyFor(SAME, owner));
    if (!a || !b) throw new Error("no keys");
    expect([daemonKeyOf(a), daemonKeyOf(b)]).toEqual([SAME, SAME]);
    await cache.saveHost("machine:a", snapshot(a, { threads: [summary("of_a")] }));
    await cache.saveHost("machine:b", snapshot(b, { threads: [summary("of_b")] }));
    await cache.saveLogs(b, [{ threadId: "t1", log: log([turn("u1", "for b")]) }]);
    expect(titles(await cache.loadTarget("machine:a", "machine:a"))).toEqual(["of_a"]);
    expect(await cache.loadLog(a, "t1")).toBeNull();
    await cache.clearTarget("machine:a");
    expect(await cache.loadTarget("machine:a", "machine:a")).toBeNull();
    expect(titles(await cache.loadTarget("machine:b", "machine:b"))).toEqual(["of_b"]);
    expect(await cache.loadLog(b, "t1")).not.toBeNull();
  });

  /** A computer's threads as an older build saved them: by the daemon's name alone. */
  async function savedBefore(backend: ReturnType<typeof memoryBackend>): Promise<void> {
    const older = new ThreadCache(backend);
    await older.saveHost("machine:a", snapshot(SAME, { machineId: "a" }));
    await older.saveLogs(SAME, [
      { threadId: "t1", log: log([turn("u1", "one")], 11) },
      { threadId: "t2", log: log([turn("u2", "two")], 12) },
    ]);
  }
  const own = savedKeyFor(SAME, "machine:a");
  const underOldName = async (backend: ReturnType<typeof memoryBackend>) =>
    (await Promise.all([backend.getAll("lists"), backend.getAll("logs")]))
      .flat()
      .filter(({ key }) => key === SAME || key.startsWith(`${SAME}\u0000`));

  it("takes over what an older build saved of the only computer, under keys of its own", async () => {
    const backend = memoryBackend();
    await savedBefore(backend);
    const cache = new ThreadCache(backend);
    const saved = await cache.loadTarget("machine:a", "machine:a");
    expect(saved?.hostKey).toBe(own);
    expect(titles(saved)).toEqual(["t1", "t2"]);
    expect((await cache.loadLog(own, "t1"))?.nextSeq).toBe(11);
    expect(await underOldName(backend)).toEqual([]);
    expect(await cache.loadHost(SAME)).toBeNull();

    // What is saved from now on takes its place, and nothing is there twice.
    await cache.saveHost("machine:a", snapshot(own, { threads: [summary("t1")] }));
    await cache.saveLogs(own, [{ threadId: "t1", log: log([turn("u1", "newer")], 20) }]);
    expect((await cache.loadLog(own, "t1"))?.nextSeq).toBe(20);
    expect((await cache.loadLog(own, "t2"))?.nextSeq).toBe(12);
    expect(await rowsIn(backend)).toEqual({ hosts: [own], lists: 1, logs: 2 });
    await cache.clearTarget("machine:a");
    expect(await rowsIn(backend)).toEqual({ hosts: [], lists: 0, logs: 0 });
  });

  it("reads nothing that a tab of the older build saves of another computer after that", async () => {
    const backend = memoryBackend();
    await savedBefore(backend);
    const cache = new ThreadCache(backend);
    await cache.loadTarget("machine:a", "machine:a");
    await cache.loadLog(own, "t1");
    const older = new ThreadCache(backend);
    await older.saveHost(
      "machine:b",
      snapshot(SAME, { machineId: "b", threads: [summary("of_b")] }),
    );
    await older.saveLogs(SAME, [{ threadId: "t1", log: log([turn("u1", "of b")], 99) }]);
    expect(titles(await cache.loadTarget("machine:a", "machine:a"))).toEqual(["t1", "t2"]);
    expect((await cache.loadLog(own, "t1"))?.nextSeq).toBe(11);
  });

  it("clears what such a tab saved of the same computer again, and keeps its own", async () => {
    const backend = memoryBackend();
    await savedBefore(backend);
    const cache = new ThreadCache(backend);
    await cache.loadTarget("machine:a", "machine:a");
    await cache.loadLog(own, "t1");
    await savedBefore(backend);
    expect((await rowsIn(backend)).hosts.sort()).toEqual([SAME, own].sort());
    expect((await cache.loadTarget("machine:a", "machine:a"))?.hostKey).toBe(own);
    expect((await cache.loadLog(own, "t2"))?.nextSeq).toBe(12);
    expect(await rowsIn(backend)).toEqual({ hosts: [own], lists: 1, logs: 2 });
  });

  describe("after the app was closed between the list and the logs", () => {
    /** The list was taken over, and the logs are still where they were. */
    async function closedBetween() {
      const backend = memoryBackend();
      await savedBefore(backend);
      const closed = new Error("the app was closed");
      const real = backend.change;
      vi.spyOn(backend, "change")
        .mockImplementationOnce(real)
        .mockRejectedValueOnce(closed)
        .mockRejectedValueOnce(closed);
      const cache = new ThreadCache(backend);
      await cache.loadTarget("machine:a", "machine:a");
      // Read where it is meanwhile.
      expect((await cache.loadLog(own, "t1"))?.nextSeq).toBe(11);
      expect(await underOldName(backend)).toHaveLength(2);
      return { backend, open: cache };
    }

    it("reads none of them once a tab of the older build wrote there, while the app stays open", async () => {
      const { backend, open } = await closedBetween();
      const older = new ThreadCache(backend);
      await older.saveHost("machine:b", snapshot(SAME, { machineId: "b" }));
      await older.saveLogs(SAME, [{ threadId: "t1", log: log([turn("u1", "of b")], 99) }]);
      expect(await open.loadLog(own, "t1")).toBeNull();
    });

    it("moves them at the next start", async () => {
      const { backend } = await closedBetween();
      const cache = new ThreadCache(backend);
      await cache.loadTarget("machine:a", "machine:a");
      expect((await cache.loadLog(own, "t1"))?.nextSeq).toBe(11);
      expect(await underOldName(backend)).toEqual([]);
      expect(await rowsIn(backend)).toEqual({ hosts: [own], lists: 1, logs: 2 });
    });

    it("uses none of them where a tab of the older build has written there since", async () => {
      const { backend } = await closedBetween();
      const older = new ThreadCache(backend);
      await older.saveHost("machine:b", snapshot(SAME, { machineId: "b" }));
      await older.saveLogs(SAME, [{ threadId: "t1", log: log([turn("u1", "of b")], 99) }]);
      const cache = new ThreadCache(backend);
      expect(titles(await cache.loadTarget("machine:a", "machine:a"))).toEqual(["t1", "t2"]);
      expect(await cache.loadLog(own, "t1")).toBeNull();
      expect(await cache.loadLog(own, "t2")).toBeNull();
    });
  });

  it("shows for neither computer what an older build saved of both under one name", async () => {
    const backend = memoryBackend();
    const cache = new ThreadCache(backend);
    await cache.saveHost("machine:a", snapshot(SAME, { machineId: "a" }));
    await cache.saveHost("machine:b", snapshot(SAME, { machineId: "b" }));
    expect(await cache.loadTarget("machine:a", "machine:a")).toBeNull();
    expect(await cache.loadTarget("machine:b", "machine:b")).toBeNull();
    expect(await rowsIn(backend)).toEqual({ hosts: [], lists: 0, logs: 0 });
  });

  it("does not take a list that names another computer of the account", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:a", snapshot(SAME, { machineId: "b" }));
    expect(await cache.loadTarget("machine:a", "machine:a")).toBeNull();
  });
});
