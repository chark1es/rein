import { describe, expect, it } from "vitest";

import type { ThreadGroupRef, ThreadSummary } from "@/gen";
import { partitionThreads } from "./inbox";
import {
  cleanGroupName,
  groupForName,
  groupUrgency,
  listedGroups,
  mergeGroups,
  namedAfter,
  newGroup,
  sectionUnits,
  shownUnitRows,
  staleGroupNames,
  unarchivedMembers,
} from "./threadGroups";

const NOW = Date.parse("2026-12-13T12:00:00.000Z");

function member(id: string, name: string, namedAt: string, joinedAt: string): ThreadGroupRef {
  return { id, name, named_at: namedAt, joined_at: joinedAt };
}

function thread(id: string, overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: id,
    workspace_path: "/work/rein",
    model: "opus",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    section: "active",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    created_at: "2026-12-13T08:00:00.000Z",
    last_activity: "2026-12-13T10:00:00.000Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    queued_count: 0,
    queue_revision: 0,
    steer: false,
    ...overrides,
  };
}

const on = () => true;
const T1 = "2026-12-13T09:00:00.000Z";
const T2 = "2026-12-13T10:00:00.000Z";
const T3 = "2026-12-13T11:00:00.000Z";

describe("mergeGroups", () => {
  it("merges members on different computers by id and takes the newest name", () => {
    // atlas renamed the group while orion was offline: orion's member still
    // carries the old name, and the list shows the new one.
    const atlas = thread("a", { group: member("g1", "Launch", T2, T1) });
    const orion = thread("b@@machine:orion", { group: member("g1", "Beta", T1, T2) });
    const groups = mergeGroups([orion, atlas], on);
    expect(groups.size).toBe(1);
    const group = groups.get("g1");
    expect(group?.name).toBe("Launch");
    expect(group?.members.map((row) => row.thread_id)).toEqual(["a", "b@@machine:orion"]);
  });

  it("keeps two groups with the same name apart", () => {
    const groups = mergeGroups(
      [
        thread("a", { group: member("g1", "Beta", T1, T1) }),
        thread("b", { group: member("g2", "Beta", T1, T1) }),
      ],
      on,
    );
    expect(groups.size).toBe(2);
  });

  it("leaves out threads whose computer has Thread groups off, and subagents", () => {
    const groups = mergeGroups(
      [
        thread("a", { group: member("g1", "Beta", T1, T1) }),
        thread("off", { group: member("g1", "Beta", T1, T1) }),
        thread("child", { parent_thread_id: "a", group: member("g1", "Beta", T1, T1) }),
      ],
      (row) => row.thread_id !== "off",
    );
    expect(groups.get("g1")?.members.map((row) => row.thread_id)).toEqual(["a"]);
  });

  it("breaks a tie on the same moment by name, as the daemon does", () => {
    expect(namedAfter({ name: "B", named_at: T1 }, { name: "A", named_at: T1 })).toBe(true);
    expect(namedAfter({ name: "A", named_at: T1 }, { name: "B", named_at: T1 })).toBe(false);
  });
});

describe("sectionUnits", () => {
  const relay = (joined: string) => ({ group: member("g1", "Relay", T1, joined) });
  const docs = (joined: string) => ({ group: member("g2", "Docs", T1, joined) });

  it("lists groups above ungrouped threads in Active, the most recently joined group first", () => {
    const rows = [
      thread("loose"),
      thread("r2", relay(T2)),
      thread("d1", docs(T3)),
      thread("r1", relay(T1)),
    ];
    const groups = mergeGroups(rows, on);
    const units = sectionUnits(rows, "active", groups, on);
    expect(
      units.map((unit) =>
        unit.kind === "group" ? `group:${unit.group.id}` : unit.thread.thread_id,
      ),
    ).toEqual(["group:g2", "group:g1", "loose"]);
    const relayUnit = units[1];
    // A group's rows are in the order they joined: the first one first.
    expect(relayUnit?.kind === "group" && relayUnit.rows.map((row) => row.thread_id)).toEqual([
      "r1",
      "r2",
    ]);
  });

  it("puts a group in Pinned where its first pinned thread is", () => {
    const rows = [thread("p1"), thread("r1", relay(T1)), thread("p2"), thread("r2", relay(T2))];
    const units = sectionUnits(rows, "pinned", mergeGroups(rows, on), on);
    expect(units.map((unit) => (unit.kind === "group" ? "group" : unit.thread.thread_id))).toEqual([
      "p1",
      "group",
      "p2",
    ]);
  });

  it("shows a closed group's rows only for the thread on screen", () => {
    const rows = [thread("r1", relay(T1)), thread("r2", relay(T2)), thread("loose")];
    const units = sectionUnits(rows, "active", mergeGroups(rows, on), on);
    expect(shownUnitRows(units, new Set(["g1"]), null).map((row) => row.thread_id)).toEqual([
      "loose",
    ]);
    expect(shownUnitRows(units, new Set(["g1"]), "r2").map((row) => row.thread_id)).toEqual([
      "r2",
      "loose",
    ]);
  });
});

describe("grouped threads and the Working section", () => {
  it("keeps a running grouped thread with its group in Active (T3)", () => {
    const running = thread("run", { working: true, tab: "working", ...relayGroup() });
    const loose = thread("loose", { working: true, tab: "working" });
    const parts = partitionThreads([running, loose], {
      now: NOW,
      workingSection: true,
      inGroup: (row) => row.group != null,
    });
    expect(parts.active.map((row) => row.thread_id)).toEqual(["run"]);
    expect(parts.working.map((row) => row.thread_id)).toEqual(["loose"]);
  });
});

function relayGroup() {
  return { group: member("g1", "Relay", T1, T1) };
}

describe("groupUrgency", () => {
  it("says the most urgent status: needs you, then unread, then working", () => {
    const working = thread("w", { working: true, tab: "working", agent_state: "thinking" });
    const unread = thread("u", { unread: true });
    const asking = thread("n", { agent_state: "awaiting_approval" });
    expect(groupUrgency([working], NOW)).toBe("working");
    expect(groupUrgency([working, unread], NOW)).toBe("unread");
    expect(groupUrgency([working, unread, asking], NOW)).toBe("needsYou");
    expect(groupUrgency([thread("idle")], NOW)).toBeNull();
  });
});

describe("listedGroups", () => {
  it("hides a group whose threads are all settled", () => {
    const settled = { settled_override: "settled" as const, section: "settled" as const };
    const groups = mergeGroups(
      [
        thread("a", { ...settled, group: member("g1", "Docs", T1, T1) }),
        thread("b", { ...settled, group: member("g1", "Docs", T1, T1) }),
        thread("c", { ...settled, group: member("g2", "Relay", T1, T1) }),
        thread("d", { group: member("g2", "Relay", T1, T1) }),
      ],
      on,
    );
    expect(listedGroups(groups).map((group) => group.id)).toEqual(["g2"]);
  });

  it("keeps an archived thread in its group but out of its count", () => {
    const away = { settled_override: "settled" as const, section: "settled" as const };
    const archived = { ...away, archived_at: T3 };
    const groups = mergeGroups(
      [
        thread("a", { ...archived, group: member("g1", "Docs", T1, T1) }),
        thread("b", { group: member("g1", "Docs", T1, T2) }),
        thread("c", { ...archived, group: member("g2", "Relay", T1, T1) }),
      ],
      on,
    );
    const docs = groups.get("g1");
    // A rename or ungroup still reaches it, so it has the group once restored.
    expect(docs?.members.map((row) => row.thread_id)).toEqual(["a", "b"]);
    expect(docs && unarchivedMembers(docs).map((row) => row.thread_id)).toEqual(["b"]);
    expect(listedGroups(groups).map((group) => group.id)).toEqual(["g1"]);
  });

  it("joins a listed group by name, and makes a new group for any other name", () => {
    const groups = mergeGroups([thread("a", { group: member("g1", "Relay", T1, T1) })], on);
    const listed = listedGroups(groups);
    expect(groupForName("relay", listed)?.id).toBe("g1");
    expect(groupForName("Docs", listed)).toBeNull();
  });
});

describe("group names", () => {
  it("cleans a typed name the way the daemon checks it", () => {
    expect(cleanGroupName("  Ship\\nthe   beta  ".replace("\\n", "\n"))).toBe("Ship the beta");
    expect(cleanGroupName("   ")).toBeNull();
    expect(cleanGroupName("x".repeat(200))).toHaveLength(80);
  });

  it("makes ids the daemon accepts", () => {
    const group = newGroup("Beta", new Date(NOW), () => "1b4e28ba-2fa1-11d2-883f-0016d3cca427");
    expect(group.id).toMatch(/^[A-Za-z0-9_-]{1,64}$/);
    expect(group.named_at).toBe(new Date(NOW).toISOString());
  });
});

describe("staleGroupNames", () => {
  it("asks a computer that missed a rename for the newest name, once per group", () => {
    const rows = [
      { machine: "local", thread: thread("a", { group: member("g1", "Launch", T2, T1) }) },
      { machine: "orion", thread: thread("b", { group: member("g1", "Beta", T1, T1) }) },
      { machine: "orion", thread: thread("c", { group: member("g1", "Beta", T1, T2) }) },
    ];
    const groups = mergeGroups(
      rows.map((row) => row.thread),
      on,
    );
    expect(staleGroupNames(rows, groups)).toEqual([
      { machine: "orion", group: { id: "g1", name: "Launch", named_at: T2 } },
    ]);
  });
});
