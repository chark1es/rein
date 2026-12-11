import { describe, expect, it } from "vitest";

import type { Project, ThreadSummary } from "@/gen";
import { scopedHostId, scopedThreadId } from "@/lib/store/machines";

import {
  folderRows,
  isFolderClosed,
  newThreadMember,
  type Prefs,
  placedProjects,
  placesOf,
  projectListsLoading,
  shortPath,
  sidebarProjects,
} from "./store";

function thread(
  overrides: Partial<ThreadSummary> & Pick<ThreadSummary, "thread_id" | "workspace_path">,
): ThreadSummary {
  const base = {
    thread_id: overrides.thread_id,
    parent_thread_id: null,
    host: "host_local",
    harness: "claude_code",
    title: overrides.thread_id,
    workspace_path: overrides.workspace_path,
    model: "claude-sonnet-5",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-11-20T10:00:00Z",
    agent_state: "done",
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
    unread: false,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    pending_guest_requests: 0,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
  } as ThreadSummary;
  return { ...base, ...overrides } as ThreadSummary;
}

describe("sidebar projects", () => {
  it("puts a thread imported from a linked worktree under the main checkout", () => {
    const main = thread({ thread_id: "th_main", workspace_path: "/code/api" });
    const worktree = thread({
      thread_id: "th_wt",
      workspace_path: "/code/api-wt",
      project_path: "/code/api",
    });

    const groups = sidebarProjects({
      visible: [main, worktree],
      all: [main, worktree],
      projects: [],
      prefs: { projectSort: "activity", threadSort: "activity", order: [] },
    });

    expect(groups).toHaveLength(1);
    // Keyed across computers by its path under home; the old host-and-folder
    // key still finds what was closed or ordered before (ADR-134).
    expect(groups[0]?.key).toBe("path:/code/api");
    expect(groups[0]?.legacyKeys).toEqual(["host_local\u0000/code/api"]);
    expect(groups[0]?.name).toBe("api");
    expect(groups[0]?.threads.map((row) => row.thread_id)).toEqual(["th_main", "th_wt"]);
  });

  it("keeps an ordinary thread in its own working folder", () => {
    const one = thread({ thread_id: "th_one", workspace_path: "/code/api" });
    const two = thread({ thread_id: "th_two", workspace_path: "/code/docs" });

    const groups = sidebarProjects({
      visible: [one, two],
      all: [one, two],
      projects: [],
      prefs: { projectSort: "activity", threadSort: "activity", order: [] },
    });

    expect(groups.map((group) => group.name).sort()).toEqual(["api", "docs"]);
  });
});

describe("sidebar projects with no Active thread", () => {
  const prefs = { projectSort: "activity", threadSort: "activity", order: [] } as const;
  const project = (name: string, created_at = "2026-11-01T00:00:00Z") => ({
    id: `proj_${name}`,
    host: "host_local",
    path: `/code/${name}`,
    name,
    created_at,
    git: true,
  });

  it("keeps a registered project's folder when its only thread is pinned above the folders", () => {
    const pinned = thread({
      thread_id: "th_pinned",
      workspace_path: "/code/api",
      pinned: true,
      last_activity: "2026-11-25T10:00:00Z",
    });
    const other = thread({
      thread_id: "th_docs",
      workspace_path: "/code/docs",
      last_activity: "2026-11-20T10:00:00Z",
    });

    const groups = sidebarProjects({
      // Pinned sits above the folders, so only the docs thread is Active.
      visible: [other],
      all: [pinned, other],
      projects: [project("api"), project("docs")],
      prefs: { ...prefs, order: [] },
    });

    expect(groups.map((group) => group.name)).toEqual(["api", "docs"]);
    const api = groups[0];
    expect(api?.threads).toEqual([]);
    expect(api?.project?.name).toBe("api");
    // Sorted by its threads' latest activity, wherever they sit now.
    expect(api?.lastActivity).toBe(Date.parse("2026-11-25T10:00:00Z"));
  });

  it("tells a kept folder with only pinned or settled threads from one with none", () => {
    const pinned = thread({ thread_id: "th_api", workspace_path: "/code/api", pinned: true });
    const active = thread({ thread_id: "th_docs", workspace_path: "/code/docs" });
    const groups = sidebarProjects({
      visible: [active],
      all: [pinned, active],
      projects: [project("api"), project("docs"), project("fresh")],
      prefs: { ...prefs, projectSort: "name", order: [] },
    });
    expect(groups.map((group) => [group.name, group.threads.length, group.hasThreads])).toEqual([
      ["api", 0, true],
      ["docs", 1, true],
      ["fresh", 0, false],
    ]);
  });

  it("drops a folder that is not a registered project once no thread of it is Active", () => {
    const settled = thread({ thread_id: "th_old", workspace_path: "/code/scratch" });
    expect(
      sidebarProjects({
        visible: [],
        all: [settled],
        projects: [],
        prefs: { ...prefs, order: [] },
      }),
    ).toEqual([]);
  });
});

describe("folderRows", () => {
  it("lists each folder's rows in order, and none for a closed folder", () => {
    const a = thread({ thread_id: "th_a", workspace_path: "/code/a" });
    const b = thread({ thread_id: "th_b", workspace_path: "/code/b" });
    const groups = sidebarProjects({
      visible: [a, b],
      all: [a, b],
      projects: [],
      prefs: { projectSort: "name", threadSort: "activity", order: [] },
    });
    expect(folderRows(groups, {}, null).map((rows) => rows.map((row) => row.thread_id))).toEqual([
      ["th_a"],
      ["th_b"],
    ]);
    expect(
      folderRows(groups, { "host_local\u0000/code/a": true }, null).map((rows) =>
        rows.map((row) => row.thread_id),
      ),
    ).toEqual([[], ["th_b"]]);
  });

  it("keeps the open thread in a closed folder, as T3 does", () => {
    const a = thread({ thread_id: "th_a", workspace_path: "/code/a" });
    const a2 = thread({ thread_id: "th_a2", workspace_path: "/code/a" });
    const b = thread({ thread_id: "th_b", workspace_path: "/code/b" });
    const groups = sidebarProjects({
      visible: [a, a2, b],
      all: [a, a2, b],
      projects: [],
      prefs: { projectSort: "name", threadSort: "activity", order: [] },
    });
    expect(
      folderRows(groups, { "host_local\u0000/code/a": true }, "th_a2").map((rows) =>
        rows.map((row) => row.thread_id),
      ),
    ).toEqual([["th_a2"], ["th_b"]]);
  });
});

describe("shortPath", () => {
  it("drops the Windows verbatim prefix", () => {
    expect(shortPath("\\\\?\\C:\\")).toBe("C:\\");
    expect(shortPath("\\\\?\\C:\\Users\\me\\repo")).toBe("C:\\Users\\me\\repo");
    expect(shortPath("\\\\?\\UNC\\server\\share\\repo")).toBe("\\\\server\\share\\repo");
  });

  it("still shortens home paths", () => {
    expect(shortPath("/home/me/repo")).toBe("~/repo");
    expect(shortPath("/srv/code", "/srv")).toBe("~/code");
  });

  it("matches a Windows home with either separator and in any case", () => {
    expect(shortPath("C:\\Users\\Me\\code\\api", "c:\\users\\me")).toBe("~\\code\\api");
    expect(shortPath("C:/Users/Me/code/api", "C:\\Users\\Me\\")).toBe("~/code/api");
    expect(shortPath("\\\\?\\C:\\Users\\Me\\api", "C:\\Users\\Me")).toBe("~\\api");
    // Another user's folder is not under this home.
    expect(shortPath("C:\\Users\\Meg\\api", "C:\\Users\\Me")).toBe("C:\\Users\\Meg\\api");
    // A Unix home stays case-sensitive.
    expect(shortPath("/srv/Code", "/SRV")).toBe("/srv/Code");
  });
});

// ---------------------------------------------------------------------------
// Every computer's projects in one sidebar (ADR-134)
// ---------------------------------------------------------------------------

const PREFS: Prefs = { projectSort: "activity", threadSort: "activity", order: [] };
const STUDIO = "machine:studio";

function registered(id: string, path: string, patch: Partial<Project> = {}): Project {
  return {
    id,
    host: "host_local",
    path,
    name: path.split("/").at(-1) ?? path,
    created_at: "2026-11-01T00:00:00Z",
    git: true,
    ...patch,
  };
}

/** A thread of the studio, as the merged list names it (scoped ids). */
function studioThread(
  overrides: Partial<ThreadSummary> & Pick<ThreadSummary, "thread_id" | "workspace_path">,
): ThreadSummary {
  return thread({
    ...overrides,
    thread_id: scopedThreadId(STUDIO, overrides.thread_id),
    host: scopedHostId(STUDIO, overrides.host ?? "host_local"),
  });
}

describe("projects across computers", () => {
  it("makes the same repository on two computers one folder with both computers' threads", () => {
    const mac = thread({
      thread_id: "th_mac",
      workspace_path: "/Users/me/code/api",
      last_activity: "2026-11-20T09:00:00Z",
    });
    const studio = studioThread({
      thread_id: "th_studio",
      workspace_path: "/home/me/src/api",
      last_activity: "2026-11-20T11:00:00Z",
    });
    const groups = sidebarProjects({
      visible: [studio, mac],
      all: [studio, mac],
      placed: [
        {
          machine: "local",
          projects: [registered("p1", "/Users/me/code/api", { repo: "github.com/acme/api" })],
          home: "/Users/me",
        },
        {
          machine: STUDIO,
          projects: [
            registered("p2", "/home/me/src/api", { repo: "github.com/acme/api", name: "API" }),
          ],
          home: "/home/me",
        },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups).toHaveLength(1);
    const [group] = groups;
    expect(group?.key).toBe("repo:github.com/acme/api");
    expect(group?.threads.map((row) => row.thread_id)).toEqual([studio.thread_id, "th_mac"]);
    // Most recently used first: the studio's checkout leads, and names it.
    expect(group?.members.map((member) => [member.machine, member.path])).toEqual([
      [STUDIO, "/home/me/src/api"],
      ["local", "/Users/me/code/api"],
    ]);
    expect(group?.members[0]?.ownHost).toBe("host_local");
    expect(group?.name).toBe("API");
    expect(group?.lastActivity).toBe(Date.parse("2026-11-20T11:00:00Z"));
  });

  it("puts an unregistered folder at a checkout's place under home in that repository", () => {
    const groups = sidebarProjects({
      visible: [studioThread({ thread_id: "s", workspace_path: "/home/me/code/api" })],
      all: [],
      placed: [
        {
          machine: "local",
          projects: [registered("p1", "/Users/me/code/api", { repo: "github.com/acme/api" })],
          home: "/Users/me",
        },
        { machine: STUDIO, projects: [], home: "/home/me" },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups.map((group) => [group.key, group.members.length])).toEqual([
      ["repo:github.com/acme/api", 2],
    ]);
  });

  it("keeps different repositories with the same folder name apart", () => {
    const groups = sidebarProjects({
      visible: [],
      all: [],
      placed: [
        {
          machine: "local",
          projects: [registered("p1", "/Users/me/api", { repo: "github.com/acme/api" })],
          home: "/Users/me",
        },
        {
          machine: STUDIO,
          projects: [registered("p2", "/home/me/api", { repo: "github.com/other/api" })],
          home: "/home/me",
        },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups.map((group) => group.key).sort()).toEqual([
      "repo:github.com/acme/api",
      "repo:github.com/other/api",
    ]);
  });

  it("keeps a folder where different repositories share its place under home apart, in any order", () => {
    const BOX = "machine:box";
    const lists = [
      {
        machine: "local",
        projects: [registered("p1", "/Users/me/code/app", { repo: "github.com/acme/app" })],
        home: "/Users/me",
      },
      {
        machine: STUDIO,
        projects: [registered("p2", "/home/me/code/app", { repo: "github.com/other/app" })],
        home: "/home/me",
      },
      { machine: BOX, projects: [], home: "/home/box" },
    ];
    const loose = thread({
      thread_id: scopedThreadId(BOX, "t"),
      host: scopedHostId(BOX, "host_local"),
      workspace_path: "/home/box/code/app",
    });
    const keys = (placed: typeof lists) =>
      sidebarProjects({ visible: [loose], all: [loose], placed, front: "local", prefs: PREFS })
        .map((group) => [group.key, group.members.map((member) => member.machine)] as const)
        .sort();
    const expected = [
      ["path:~/code/app", [BOX]],
      ["repo:github.com/acme/app", ["local"]],
      ["repo:github.com/other/app", [STUDIO]],
    ];
    // The unregistered folder on the third computer joins neither.
    expect(keys(lists)).toEqual(expected);
    expect(keys([...lists].reverse())).toEqual(expected);
  });

  it("groups folders with no repository by their path under home", () => {
    const groups = sidebarProjects({
      visible: [
        thread({ thread_id: "a", workspace_path: "/Users/me/notes" }),
        studioThread({ thread_id: "b", workspace_path: "/home/me/notes" }),
        studioThread({ thread_id: "c", workspace_path: "/srv/notes" }),
      ],
      all: [],
      placed: [
        { machine: "local", projects: [], home: "/Users/me" },
        { machine: STUDIO, projects: [], home: "/home/me" },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups.map((group) => [group.key, group.threads.length]).sort()).toEqual([
      ["path:/srv/notes", 1],
      ["path:~/notes", 2],
    ]);
  });

  it("groups a Windows folder with the same place under home on another computer", () => {
    const groups = sidebarProjects({
      visible: [
        thread({ thread_id: "a", workspace_path: "/Users/me/code/notes" }),
        studioThread({ thread_id: "b", workspace_path: "C:\\Users\\Me\\code\\notes" }),
      ],
      all: [],
      placed: [
        { machine: "local", projects: [], home: "/Users/me" },
        { machine: STUDIO, projects: [], home: "c:\\users\\me" },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups.map((group) => [group.key, group.threads.length])).toEqual([
      ["path:~/code/notes", 2],
    ]);
  });

  it("shows another computer's projects even when the one in front has none", () => {
    const groups = sidebarProjects({
      visible: [],
      all: [],
      placed: [
        { machine: "local", projects: [], home: null },
        { machine: STUDIO, projects: [registered("p2", "/home/me/web")], home: "/home/me" },
      ],
      front: "local",
      prefs: PREFS,
    });
    expect(groups.map((group) => group.name)).toEqual(["web"]);
    expect(groups[0]?.host).toBe(scopedHostId(STUDIO, "host_local"));
  });

  it("waits for every computer that said hello before a list counts as answered", () => {
    const entry = (host: string, loaded: boolean) => ({
      projects: [],
      loaded,
      failed: false,
      host,
      home: null,
    });
    const hosts: Record<string, string | null> = { local: "host_a", [STUDIO]: "host_b" };
    const hostOf = (machine: string) => hosts[machine] ?? null;
    // The studio's list is still on its way.
    expect(projectListsLoading({ local: entry("host_a", true) }, ["local", STUDIO], hostOf)).toBe(
      true,
    );
    // An answer for another daemon on that computer does not count.
    expect(
      projectListsLoading(
        { local: entry("host_a", true), [STUDIO]: entry("host_old", true) },
        ["local", STUDIO],
        hostOf,
      ),
    ).toBe(true);
    expect(
      projectListsLoading(
        { local: entry("host_a", true), [STUDIO]: entry("host_b", true) },
        ["local", STUDIO],
        hostOf,
      ),
    ).toBe(false);
    // A computer that has not said hello yet has nothing to wait for here.
    hosts[STUDIO] = null;
    expect(projectListsLoading({ local: entry("host_a", true) }, ["local", STUDIO], hostOf)).toBe(
      false,
    );
  });

  it("forgets a computer that is no longer connected", () => {
    const lists = {
      local: { projects: [], loaded: true, failed: false, host: "host_local", home: null },
      [STUDIO]: {
        projects: [registered("p2", "/home/me/web")],
        loaded: true,
        failed: false,
        host: "host_local",
        home: null,
      },
    };
    expect(placedProjects(lists, ["local", STUDIO]).map((list) => list.machine)).toEqual([
      "local",
      STUDIO,
    ]);
    expect(placedProjects(lists, ["local"]).map((list) => list.machine)).toEqual(["local"]);
  });

  it("puts every computer's chats in one folder", () => {
    const groups = sidebarProjects({
      visible: [
        thread({ thread_id: "a", workspace_path: "/chats/a", chat: true }),
        studioThread({ thread_id: "b", workspace_path: "/chats/b", chat: true }),
      ],
      all: [],
      placed: [],
      front: "local",
      prefs: PREFS,
    });
    expect(groups).toHaveLength(1);
    expect(groups[0]?.chat).toBe(true);
    expect(groups[0]?.threads).toHaveLength(2);
  });

  it("keeps a folder's closed state and manual place from before grouping", () => {
    const groups = sidebarProjects({
      visible: [],
      all: [],
      placed: [
        {
          machine: "local",
          projects: [registered("p1", "/code/api"), registered("p2", "/code/web")],
          home: null,
        },
      ],
      front: "local",
      prefs: {
        projectSort: "manual",
        threadSort: "activity",
        order: ["host_local\u0000/code/web"],
      },
    });
    expect(groups.map((group) => group.name)).toEqual(["web", "api"]);
    const web = groups[0];
    if (!web) throw new Error("no group");
    expect(isFolderClosed({ "host_local\u0000/code/web": true }, web)).toBe(true);
    // Toggled since, under its new key: that wins.
    expect(isFolderClosed({ "host_local\u0000/code/web": true, [web.key]: false }, web)).toBe(
      false,
    );
  });
});

describe("where a project's new thread starts", () => {
  const group = {
    key: "repo:github.com/acme/api",
    members: [
      {
        machine: STUDIO,
        host: scopedHostId(STUDIO, "host_local"),
        ownHost: "host_local",
        path: "/home/me/api",
        project: null,
        lastActivity: 2,
      },
      {
        machine: "local",
        host: "host_local",
        ownHost: "host_local",
        path: "/Users/me/api",
        project: null,
        lastActivity: 1,
      },
    ],
  };
  const online = (machines: string[]) => (machine: string) => machines.includes(machine);

  it("uses the computer the project's last new thread started on while it is online", () => {
    expect(newThreadMember(group, online(["local", STUDIO]), STUDIO, "local")?.machine).toBe(
      "local",
    );
    // Remembered but asleep: the only one online instead.
    expect(newThreadMember(group, online([STUDIO]), "local", "local")?.machine).toBe(STUDIO);
  });

  it("prefers the computer in front when several are online and none is remembered", () => {
    expect(newThreadMember(group, online(["local", STUDIO]), "local", null)?.machine).toBe("local");
    expect(newThreadMember(group, online(["local", STUDIO]), null, null)?.machine).toBe(STUDIO);
  });

  it("offers one place per computer for the draft's computer choice", () => {
    expect(placesOf(group)).toEqual([
      { machine: STUDIO, host: "host_local", workspace: "/home/me/api" },
      { machine: "local", host: "host_local", workspace: "/Users/me/api" },
    ]);
  });
});
