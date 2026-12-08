import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { threadSummary } from "@/test/threadSummary";
import { buildGlance, GLANCE_ROWS, glanceThreads } from "./glance";

const now = Date.parse("2026-12-08T12:00:00Z");

function thread(id: string, overrides: Partial<ThreadSummary>): ThreadSummary {
  return threadSummary({
    thread_id: id,
    title: `Thread ${id}`,
    section: "active",
    working: false,
    needs_attention: false,
    agent_state: "idle",
    last_activity: "2026-12-08T11:00:00Z",
    ...overrides,
  });
}

function byId(...threads: ThreadSummary[]): Record<string, ThreadSummary> {
  return Object.fromEntries(threads.map((entry) => [entry.thread_id, entry]));
}

describe("the glance snapshot", () => {
  it("lists what needs you first, approvals before the rest, then what is working", () => {
    const snapshot = buildGlance(
      byId(
        thread("w1", {
          working: true,
          agent_state: "thinking",
          last_activity: "2026-12-08T11:59:00Z",
        }),
        thread("f1", { needs_attention: true, agent_state: "error" }),
        thread("a1", {
          needs_attention: true,
          agent_state: "awaiting_approval",
          workspace_path: "/home/me/api",
        }),
        thread("idle", {}),
      ),
      now,
    );
    expect(snapshot.rows.map((row) => row.id)).toEqual(["a1", "f1", "w1"]);
    expect(snapshot.rows[0]).toEqual({
      id: "a1",
      title: "Thread a1",
      detail: "api · Needs approval",
      state: "approval",
      url: "rein://thread/a1",
    });
    expect(snapshot.needsYou).toBe(2);
    expect(snapshot.working).toBe(1);
    expect(snapshot.headline).toBe("2 need you · 1 working");
  });

  it("leaves out settled, snoozed and child threads", () => {
    const snapshot = buildGlance(
      byId(
        thread("settled", { working: true, settled_override: "settled" }),
        thread("snoozed", {
          needs_attention: true,
          agent_state: "error",
          snoozed_until: "2026-12-09T00:00:00Z",
        }),
        thread("child", { working: true, parent_thread_id: "parent" }),
      ),
      now,
    );
    expect(snapshot.rows).toEqual([]);
    expect(snapshot.headline).toBe("No agents running");
  });

  it("shows at most a large widget's rows, but counts them all", () => {
    const many = Array.from({ length: 7 }, (_, at) =>
      thread(`w${at}`, { working: true, agent_state: "thinking" }),
    );
    const snapshot = buildGlance(byId(...many), now);
    expect(snapshot.rows).toHaveLength(GLANCE_ROWS);
    expect(snapshot.working).toBe(7);
    expect(snapshot.headline).toBe("7 working");
  });

  it("names an untitled thread, and a link that survives any id", () => {
    const snapshot = buildGlance(
      byId(thread("th/1", { title: "  ", working: true, agent_state: "editing" })),
      now,
    );
    expect(snapshot.rows[0]?.title).toBe("Untitled thread");
    expect(snapshot.rows[0]?.url).toBe("rein://thread/th%2F1");
  });

  it("carries nothing but titles, projects and state words", () => {
    const snapshot = buildGlance(
      byId(thread("a1", { needs_attention: true, agent_state: "awaiting_approval" })),
      now,
    );
    expect(Object.keys(snapshot).sort()).toEqual(
      ["at", "headline", "needsYou", "rows", "v", "words", "working"].sort(),
    );
    expect(Object.keys(snapshot.rows[0] ?? {}).sort()).toEqual(
      ["detail", "id", "state", "title", "url"].sort(),
    );
  });

  it("is worded by the app's translations", () => {
    const keys: string[] = [];
    const t = (key: string, options?: Record<string, unknown>) => {
      keys.push(key);
      return options?.count === undefined ? `<${key}>` : `<${key}:${String(options.count)}>`;
    };
    const snapshot = buildGlance(
      byId(thread("w1", { working: true, agent_state: "thinking" })),
      now,
      t,
    );
    expect(snapshot.headline).toBe("<settings:glance.working:1>");
    expect(snapshot.rows[0]?.detail).toBe("rein · <settings:glance.state.working>");
    expect(snapshot.words).toEqual({
      empty: "<settings:glance.empty>",
      stale: "<settings:glance.stale>",
      title: "<settings:glance.title>",
    });
  });
});

describe("the threads the glance reads (ADR-115)", () => {
  const thread = (id: string, title: string) => threadSummary({ thread_id: id, title });

  it("waits until some computer has sent its list", () => {
    expect(glanceThreads({ threads: {}, lastSyncAt: null })).toBeNull();
    expect(
      glanceThreads({
        threads: {},
        lastSyncAt: null,
        elsewhere: { "machine:m_laptop": { threads: {}, lastSyncAt: 5 } },
      }),
    ).toEqual({});
  });

  it("reads every connected computer's threads, each under its own computer", () => {
    const threads = glanceThreads({
      focus: "local",
      threads: { t_1: thread("t_1", "On the desktop") },
      lastSyncAt: 1,
      elsewhere: {
        "machine:m_laptop": { threads: { t_1: thread("t_1", "On the laptop") }, lastSyncAt: 2 },
      },
    });
    expect(Object.keys(threads ?? {}).sort()).toEqual([
      "t_1@@local",
      "t_1@@machine:m_laptop",
    ]);
    const rows = buildGlance(threads ?? {}, Date.now()).rows;
    expect(rows.map((row) => row.url)).not.toContain("rein://thread/t_1");
  });

  it("keeps a single computer's ids as they were", () => {
    const own = { t_1: thread("t_1", "Only one") };
    expect(glanceThreads({ focus: "local", threads: own, lastSyncAt: 1, elsewhere: {} })).toBe(own);
  });
});
