import { afterEach, describe, expect, it } from "vitest";
import { threadProject } from "@/components/inbox/ThreadSections";
import { sidebarProjects } from "@/features/projects/store";
import type { Project, ThreadSummary } from "@/gen";
import { isChatsKey, projectKey } from "@/lib/grouping";

import { ADD_VALUE, CHAT_VALUE, chooserProjects, chooserRows } from "./chooser";
import {
  beginAddThenThread,
  bindPendingAdd,
  clearPendingAdd,
  markAdded,
  pendingAdd,
} from "./continueAfterAdd";

function thread(
  overrides: Partial<ThreadSummary> & Pick<ThreadSummary, "thread_id" | "workspace_path">,
): ThreadSummary {
  return {
    parent_thread_id: null,
    host: "host_local",
    harness: "claude_code",
    title: overrides.thread_id,
    model: "default",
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
    needs_attention: false,
    unread: false,
    ...overrides,
  } as ThreadSummary;
}

function project(id: string, path: string, overrides: Partial<Project> = {}): Project {
  return {
    id,
    host: "host_local",
    path,
    name: path.split("/").at(-1) ?? path,
    created_at: "2026-11-01T00:00:00Z",
    git: true,
    ...overrides,
  };
}

const HOSTS = new Set(["host_local"]);
const WORDS = {
  chat: "No project",
  chatKeywords: ["A chat in its own folder", "chat"],
  add: "Add project…",
  addKeywords: ["Open a folder or clone a repository"],
};

describe("new thread chooser", () => {
  it("lists projects most recently used first, with the current one leading", () => {
    const projects = [
      project("p_api", "/code/api"),
      project("p_web", "/code/web"),
      project("p_old", "/code/old", { created_at: "2026-10-01T00:00:00Z" }),
    ];
    const threads = [
      thread({
        thread_id: "t1",
        workspace_path: "/code/web",
        last_activity: "2026-11-30T00:00:00Z",
      }),
      thread({
        thread_id: "t2",
        workspace_path: "/code/api",
        last_activity: "2026-11-29T00:00:00Z",
      }),
      // A folder with threads but no registered project is offered too.
      thread({
        thread_id: "t3",
        workspace_path: "/tmp/scratch",
        last_activity: "2026-11-28T00:00:00Z",
      }),
    ];
    const listed = chooserProjects({ projects, threads, hosts: HOSTS, current: null });
    expect(listed.map((entry) => entry.path)).toEqual([
      "/code/web",
      "/code/api",
      "/tmp/scratch",
      "/code/old",
    ]);
    expect(listed.find((entry) => entry.path === "/tmp/scratch")?.git).toBe(false);

    const current = threads[1] ?? null;
    const withCurrent = chooserProjects({ projects, threads, hosts: HOSTS, current });
    expect(withCurrent[0]).toMatchObject({ path: "/code/api", current: true });
  });

  it("leaves out chats, subagents and hosts that cannot start a thread", () => {
    const listed = chooserProjects({
      projects: [project("p_far", "/code/far", { host: "host_far" })],
      threads: [
        thread({ thread_id: "chat", workspace_path: "/home/me/rein/chats/trip", chat: true }),
        thread({ thread_id: "child", workspace_path: "/code/child", parent_thread_id: "x" }),
        thread({ thread_id: "far", workspace_path: "/code/far2", host: "host_far" }),
      ],
      hosts: HOSTS,
      current: null,
    });
    expect(listed).toEqual([]);
  });

  it("puts No project after the most recent project and Add project last", () => {
    const listed = chooserProjects({
      projects: [project("a", "/code/a"), project("b", "/code/b")],
      threads: [],
      hosts: HOSTS,
      current: null,
    });
    expect(chooserRows(listed, "", WORDS).map((row) => row.kind)).toEqual([
      "project",
      "chat",
      "project",
      "add",
    ]);
    // With no projects at all, a chat or a new project are the choices.
    expect(chooserRows([], "", WORDS).map((row) => row.value)).toEqual([CHAT_VALUE, ADD_VALUE]);
  });

  it("searches project names and paths, keeping the actions whose words match", () => {
    const listed = chooserProjects({
      projects: [project("api", "/code/api"), project("web", "/srv/web-app")],
      threads: [],
      hosts: HOSTS,
      current: null,
    });
    expect(chooserRows(listed, "srv", WORDS).map((row) => row.value)).toEqual([
      "project:host_local\u0000/srv/web-app",
    ]);
    expect(chooserRows(listed, "chat", WORDS).map((row) => row.value)).toEqual([CHAT_VALUE]);
    expect(chooserRows(listed, "clone", WORDS).map((row) => row.value)).toEqual([ADD_VALUE]);
  });
});

describe("continuing after Add project", () => {
  afterEach(() => clearPendingAdd());

  it("continues only into the project the add itself named", () => {
    const added = project("c", "/code/c");
    markAdded(added);
    expect(pendingAdd()).toBeNull();

    beginAddThenThread(() => true);
    expect(pendingAdd()).toEqual({ added: null, continueInto: expect.any(Function) });
    markAdded(added);
    expect(pendingAdd()?.added).toBe(added);
  });

  it("belongs to the one Add project opening that followed it", () => {
    beginAddThenThread(() => true);
    bindPendingAdd(3);
    expect(pendingAdd()?.opening).toBe(3);
    // The same opening again changes nothing.
    bindPendingAdd(3);
    expect(pendingAdd()?.opening).toBe(3);
    // Opening 3 closed unheard; the sidebar opens Add project again: the add
    // begun for a new thread is over, and the sidebar's add never continues it.
    bindPendingAdd(4);
    expect(pendingAdd()).toBeNull();
    markAdded(project("c", "/code/c"));
    expect(pendingAdd()).toBeNull();
  });

  it("forgets an older wait when a newer one is current", () => {
    beginAddThenThread(() => true);
    const older = pendingAdd();
    beginAddThenThread(() => true);
    if (older) clearPendingAdd(older);
    expect(pendingAdd()).not.toBeNull();
  });
});

describe("chats in the sidebar", () => {
  it("groups every chat on a host under one Chats group", () => {
    const first = thread({
      thread_id: "c1",
      workspace_path: "/home/me/rein/chats/plan-a-trip",
      chat: true,
    });
    const second = thread({
      thread_id: "c2",
      workspace_path: "/home/me/rein/chats/plan-a-trip-2",
      chat: true,
    });
    const work = thread({ thread_id: "w", workspace_path: "/code/api" });
    expect(projectKey(first)).toBe(projectKey(second));
    expect(isChatsKey(projectKey(first))).toBe(true);
    expect(isChatsKey(projectKey(work))).toBe(false);

    const groups = sidebarProjects({
      visible: [first, second, work],
      all: [first, second, work],
      projects: [],
      prefs: { projectSort: "name", threadSort: "activity", order: [] },
    });
    const chats = groups.find((group) => group.chat);
    expect(chats).toMatchObject({ name: "Chats", host: "host_local" });
    expect(chats?.threads.map((entry) => entry.thread_id)).toEqual(["c1", "c2"]);
    expect(groups.filter((group) => !group.chat).map((group) => group.name)).toEqual(["api"]);
  });

  it("names a chat's project as Chats, not its folder", () => {
    expect(
      threadProject(thread({ thread_id: "c", workspace_path: "/h/chats/x", chat: true })),
    ).toBe("Chats");
  });
});
