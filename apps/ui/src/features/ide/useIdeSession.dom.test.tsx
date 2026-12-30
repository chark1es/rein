// @vitest-environment jsdom

import { renderHook } from "@testing-library/react";
import { act, useEffect, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  FsBranchList,
  FsDiff,
  FsDiffCommitList,
  FsDiffFiles,
  FsFileContent,
  FsListing,
  FsTurnChanges,
  HostId,
  ThreadId,
  TurnId,
} from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { resetKeptHostsForTests, setKeptHosts } from "@/lib/keptHost";
import { forgetLongRefused, forgetSavedThreads } from "@/lib/store/cache/instance";
import { resetKeptWorkForTests, useUnsentWork } from "@/lib/store/cache/keptWork";
import { endRefusals, noteAccepted, noteRefusal, REFUSED_KEEP_MS } from "@/lib/store/refusals";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { reachDaemon } from "@/test/workOwner";
import { otherBranchOf } from "./keptEdits";
import {
  DIFF_REFRESH_MS,
  folderOwner,
  type IdeSession,
  ideCacheForTests,
  isDirtyTab,
  useIdeSession,
  type WorkspaceOption,
} from "./useIdeSession";
import { IDE_WORKSPACES_FULL } from "./workspaceCache";

await ensureNamespaces(["ide"]);

type Request = {
  type: string;
  path?: string;
  against?: FsDiff["against"];
  content?: string;
  base_etag?: string | null;
  search_id?: string;
};

const state = vi.hoisted(() => ({
  requests: [] as Request[],
  /** The daemon lists branches in pages. */
  pages: false,
  /** The next request of this type waits for `promise` before it answers. */
  holds: [] as Array<{ type: string; promise: Promise<void> }>,
  /** The next request of this type fails after being recorded. */
  fail: null as { type: string; error: Error } | null,
  /** The next write reaches the disk, but its answer is lost with the connection. */
  loseAnswer: false,
  /** The next writes each find this text on disk instead of what they were based on. */
  conflicts: [] as string[],
  /** A write must name the text on disk, as the daemon's does. */
  checkEtags: false,
  /** A read answers with the text from when it was sent, however late it arrives. */
  readsWhenSent: false,
  /** A file's text on disk, when a test needs more than `<path>\n`. */
  files: {} as Record<string, string>,
  /** Files that are not text any more: a read has no content for them. */
  binary: new Set<string>(),
  /** What a file was called before it was renamed, as its diff says. */
  oldPaths: {} as Record<string, string>,
  /** The files a folder lists, by its path; `null` once it is gone. */
  folders: {} as Record<string, string[] | null>,
  /** Tells the hook that a watch is back after changes nobody sent. */
  missed: null as (() => void) | null,
  ends: new Set<() => void>(),
  /** Daemon events the hook listens to. */
  listeners: [] as Array<(envelope: { event: unknown }) => void>,
  branches: {
    branches: ["main", "feature"],
    default_base: "main",
  } as FsBranchList,
  commits: {
    base: "main",
    merge_base: "base-sha",
    commits: [
      {
        sha: "commit-1",
        short_sha: "c1",
        subject: "first",
        author: "you",
        authored_at: "2026-03-04T12:00:00Z",
      },
    ],
    truncated: false,
  } as FsDiffCommitList,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    get searchDetails() {
      return state.pages;
    },
    onSessionEnd: (listener: () => void) => {
      state.ends.add(listener);
      return () => state.ends.delete(listener);
    },
    request: async (request: Request) => {
      state.requests.push(request);
      // Numbered when sent, so a held start still answers with its own id.
      const sent = state.requests.filter((entry) => entry.type === request.type).length;
      const seen =
        state.readsWhenSent && request.type === "fs_read" ? file(request.path ?? "") : null;
      const held = state.holds.findIndex((hold) => hold.type === request.type);
      if (held >= 0) {
        const heldRequest = state.holds[held];
        state.holds.splice(held, 1);
        if (heldRequest) await heldRequest.promise;
      }
      if (state.fail && state.fail.type === request.type) {
        const fail = state.fail;
        state.fail = null;
        throw fail.error;
      }
      switch (request.type) {
        case "fs_list":
          if (state.folders[request.path ?? ""] === null) {
            throw new ReinRequestError(protoError("not_found", "no such folder"));
          }
          return { type: "fs_listing", listing: listing(request.path ?? "") };
        case "fs_read":
          return { type: "fs_file", file: seen ?? file(request.path ?? "") };
        case "fs_diff":
          return { type: "fs_diff", diff: diff(request.path ?? "", request.against) };
        case "fs_diff_files":
          return { type: "fs_diff_files", files: diffFiles(request.against) };
        case "fs_diff_commits":
          return { type: "fs_diff_commits", commits: state.commits };
        case "fs_branches":
          return { type: "fs_branches", branches: state.branches };
        case "fs_turn_changes":
          return { type: "fs_turn_changes", changes: changes() };
        case "fs_search":
          return {
            type: "fs_search_started",
            search_id: `search-${sent}`,
          };
        case "fs_search_cancel":
          return { type: "ack" };
        case "fs_write":
          if (state.checkEtags && request.base_etag !== file(request.path ?? "").etag) {
            state.conflicts = [state.files[request.path ?? ""] ?? ""];
          }
          if (state.conflicts.length > 0) {
            const theirs = state.conflicts.shift() as string;
            state.files[request.path ?? ""] = theirs;
            return {
              type: "fs_written",
              result: {
                path: request.path ?? "",
                etag: "",
                size_bytes: 0,
                modified_at: null,
                conflict: {
                  expected_etag: request.base_etag ?? null,
                  current_etag: state.checkEtags
                    ? file(request.path ?? "").etag
                    : `etag-theirs-${theirs}`,
                  current_content: theirs,
                },
              },
            };
          }
          state.files[request.path ?? ""] = request.content ?? "";
          if (state.loseAnswer) {
            state.loseAnswer = false;
            throw new Error("The daemon connection is offline.");
          }
          return {
            type: "fs_written",
            result: {
              path: request.path ?? "",
              etag: state.checkEtags
                ? file(request.path ?? "").etag
                : `etag-written-${state.requests.length}`,
              size_bytes: request.content?.length ?? 0,
              modified_at: null,
              conflict: null,
            },
          };
        default:
          throw new Error(`unexpected request ${request.type}`);
      }
    },
  }),
  onAppEvent: (listener: (envelope: { event: unknown }) => void) => {
    state.listeners.push(listener);
    return () => {
      state.listeners = state.listeners.filter((entry) => entry !== listener);
    };
  },
}));

vi.mock("@/lib/client/fsWatch", () => ({
  retainWorkspaceWatch: (_host: string, _workspace: string, onMissed?: () => void) => {
    state.missed = onMissed ?? null;
    return () => {
      state.missed = null;
    };
  },
}));

const workspace: WorkspaceOption = {
  path: "/work",
  host: "host_1" as HostId,
  threadId: null,
  threadTitle: null,
  turnId: null,
  harness: null,
};

let project = 0;

function listing(path: string): FsListing {
  const entries =
    path in state.folders || path === ""
      ? (state.folders[path] ?? ["a.ts", "b.ts"]).map((name) => ({
          name,
          path: path === "" ? name : `${path}/${name}`,
          kind: "file" as const,
          size_bytes: 10,
          modified_at: null,
          git_status: null,
        }))
      : [];
  return { workspace: "/work", path, entries, truncated: false };
}

function file(path: string): FsFileContent {
  const content = state.files[path] ?? `${path}\n`;
  const binary = state.binary.has(path);
  return {
    path,
    content: binary ? null : content,
    etag: state.checkEtags ? `etag of ${content}` : `etag-${path}`,
    encoding: "utf-8",
    size_bytes: content.length,
    binary,
    truncated: false,
    bytes_base64: null,
    bytes_omitted: null,
    content_omitted: null,
    modified_at: null,
    hint: null,
  };
}

function diff(path: string, against?: FsDiff["against"]): FsDiff {
  const scope = against ?? { kind: "head" };
  return {
    path,
    against: scope,
    label:
      scope.kind === "head"
        ? "HEAD"
        : scope.kind === "base"
          ? "vs main"
          : scope.kind === "commit"
            ? "Commit c1"
            : "Turn 1",
    before: "before\n",
    after: `${path}\n`,
    ...(state.oldPaths[path] ? { old_path: state.oldPaths[path] } : {}),
    binary: false,
    too_large: false,
    note: null,
  };
}

function diffFiles(against?: FsDiff["against"]): FsDiffFiles {
  const scope = against ?? { kind: "base", base: null };
  return {
    against: scope,
    label: scope.kind === "commit" ? "Commit c1" : "vs main",
    base: scope.kind === "base" ? (scope.base ?? "main") : null,
    merge_base: scope.kind === "base" ? "base-sha" : null,
    files: [
      {
        path: "a.ts",
        old_path: null,
        status: "modified",
        added: 1,
        removed: 1,
        binary: false,
        counts_omitted: false,
      },
      {
        path: "b.ts",
        old_path: null,
        status: "modified",
        added: 1,
        removed: 1,
        binary: false,
        counts_omitted: false,
      },
    ],
    truncated: false,
    note: null,
  };
}

function changes(): FsTurnChanges {
  return { thread_id: "th_1", turn_id: "turn_1", complete: false, files: [], note: null };
}

let latest: IdeSession | null = null;
let roots: Root[] = [];
/** Runs once the hook took another workspace, before its tabs are drawn. */
let beforeRedraw: (() => void) | null = null;
let setEpoch: ((updater: (value: number) => number) => void) | null = null;

function Harness() {
  const [epoch, set] = useState(0);
  setEpoch = set;
  latest = useIdeSession(workspace);
  // The hook only re-reads the workspace when the pane renders again.
  void epoch;
  // biome-ignore lint/correctness/useExhaustiveDependencies: the workspace is the trigger.
  useEffect(() => beforeRedraw?.(), [workspace.path]);
  return null;
}

/** Moves the mounted pane to another workspace, through a real re-render. */
async function switchWorkspace(path: string): Promise<void> {
  workspace.path = path;
  await act(async () => {
    setEpoch?.((value) => value + 1);
  });
  await flush();
}

async function mount(): Promise<void> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => root.render(<Harness />));
  roots.push(root);
  await flush();
}

/** Lets queued promise callbacks run inside act. */
async function flush(times = 8): Promise<void> {
  await act(async () => {
    for (let index = 0; index < times; index += 1) await Promise.resolve();
  });
}

async function waitFor(check: () => boolean, tries = 50): Promise<void> {
  for (let index = 0; index < tries; index += 1) {
    if (check()) return;
    await flush(1);
  }
  throw new Error("condition never became true");
}

/** Makes the next request of `type` wait; call the returned function to answer. */
function holdNext(type: string): () => void {
  let release!: () => void;
  const promise = new Promise<void>((resolve) => {
    release = resolve;
  });
  state.holds.push({ type, promise });
  return release;
}

/** Makes the next request of `type` fail, as a dropped connection would. */
function failNext(type: string): void {
  state.fail = { type, error: new Error("The daemon connection is offline.") };
}

/** Releases a held reply and lets its callbacks run. */
async function releaseHold(release: () => void): Promise<void> {
  await act(async () => {
    release();
    await Promise.resolve();
  });
  await flush();
}

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  project += 1;
  // A fresh path keeps the hook's per-project tab cache (module state) out of
  // the next test.
  workspace.path = `/work-${project}`;
  workspace.threadId = null;
  workspace.turnId = null;
  workspace.activity = null;
  state.requests = [];
  state.holds = [];
  state.fail = null;
  state.conflicts = [];
  state.loseAnswer = false;
  state.checkEtags = false;
  state.readsWhenSent = false;
  beforeRedraw = null;
  state.files = {};
  state.binary.clear();
  state.oldPaths = {};
  state.folders = {};
  state.missed = null;
  state.ends.clear();
  state.listeners = [];
  state.branches = { branches: ["main", "feature"], default_base: "main" };
  state.commits = {
    base: "main",
    merge_base: "base-sha",
    commits: [
      {
        sha: "commit-1",
        short_sha: "c1",
        subject: "first",
        author: "you",
        authored_at: "2026-03-04T12:00:00Z",
      },
    ],
    truncated: false,
  };
  latest = null;
});

afterEach(() => {
  for (const root of roots) act(() => root.unmount());
  roots = [];
  document.body.innerHTML = "";
});

describe("the diff pane follows the file in front of it", () => {
  it("shows the active tab's file when the pane is entered, not a stale diff path", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    await act(async () => {
      await latest?.openDiff("a.ts", "head");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");

    await act(async () => {
      latest?.openFile("b.ts");
    });
    await waitFor(() => latest?.active?.path === "b.ts");

    state.requests = [];
    await act(async () => {
      await latest?.selectDiffSource("head");
    });
    await waitFor(() => latest?.state.diff?.path === "b.ts");

    const diffRequests = state.requests.filter((request) => request.type === "fs_diff");
    expect(diffRequests.at(-1)?.path).toBe("b.ts");
    // A comment is filed under this path, so it must be the tab's file too.
    expect(latest?.state.diffPath).toBe("b.ts");
  });
});

describe("the wider review lists stay current", () => {
  it("re-reads the branch list each time Branch is entered", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diffSource === "branch");
    expect(state.requests.filter((request) => request.type === "fs_branches")).toHaveLength(1);

    state.branches = {
      branches: ["main", "feature", "feature/just-fetched"],
      default_base: "main",
    };
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diffSource === "branch");

    expect(state.requests.filter((request) => request.type === "fs_branches")).toHaveLength(2);
    expect(latest?.state.diffBranches?.branches).toContain("feature/just-fetched");
  });

  it("leaves the branches to the picker of a daemon that lists them in pages (ADR-314)", async () => {
    state.pages = true;
    try {
      await mount();
      await waitFor(() => latest?.active?.path === "a.ts");
      await act(async () => {
        await latest?.selectDiffSource("branch");
      });
      await waitFor(() => latest?.state.diff?.against?.kind === "base");
      expect(state.requests.filter((request) => request.type === "fs_branches")).toEqual([]);
      expect(latest?.state.branchesLoading).toBe(false);
    } finally {
      state.pages = false;
    }
  });

  it("re-reads the commit list on entry and on an explicit refresh", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diffSource === "commit");
    expect(state.requests.filter((request) => request.type === "fs_diff_commits")).toHaveLength(1);

    // The agent just committed. Entering Commits again must not answer from
    // the list the pane fetched before that.
    state.commits = {
      ...state.commits,
      commits: [
        {
          sha: "commit-2",
          short_sha: "c2",
          subject: "the agent's new commit",
          author: "agent",
          authored_at: "2026-03-04T12:01:00Z",
        },
        ...state.commits.commits,
      ],
    };
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diffSource === "commit");
    expect(state.requests.filter((request) => request.type === "fs_diff_commits")).toHaveLength(2);
    expect(latest?.state.diffCommits?.commits[0]?.sha).toBe("commit-2");

    state.commits = {
      ...state.commits,
      commits: [
        {
          sha: "commit-3",
          short_sha: "c3",
          subject: "another commit",
          author: "agent",
          authored_at: "2026-03-04T12:02:00Z",
        },
        ...state.commits.commits,
      ],
    };
    await act(async () => {
      await latest?.refreshDiffLists();
    });
    await waitFor(() => latest?.state.diffCommits?.commits[0]?.sha === "commit-3");
    expect(state.requests.filter((request) => request.type === "fs_diff_commits")).toHaveLength(3);
  });
});

describe("a dropped reply never leaves a spinner behind", () => {
  it("clears the abandoned diff spinner when a Branch list takes over", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // A HEAD diff is out and its reply is held.
    const releaseDiff = holdNext("fs_diff");
    await act(async () => {
      void latest?.openDiff("a.ts", "head");
    });
    await waitFor(() => latest?.state.diffLoading === true);

    // Branch is picked while that reply is still missing, and its own file
    // list is held too. The old diff request is abandoned: its spinner must
    // not speak for the Branch load.
    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diffLoading).toBe(false);
    expect(latest?.state.diff).toBeNull();

    // The abandoned reply landing later changes nothing.
    await releaseHold(releaseDiff);
    expect(latest?.state.diffLoading).toBe(false);
    expect(latest?.state.diff).toBeNull();

    await releaseHold(releaseFiles);
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.diffLoading).toBe(false);
  });

  it("clears the changed-file spinner when another source supersedes it", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    await act(async () => {
      await latest?.selectDiffSource("head");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.filesLoading).toBe(false);

    await releaseHold(releaseFiles);
    // The abandoned Branch list never paints over the Uncommitted choice.
    expect(latest?.state.diffFiles).toBeNull();
    expect(latest?.state.filesLoading).toBe(false);
  });

  it("clears the commit-list spinner when another source supersedes it", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    const releaseCommits = holdNext("fs_diff_commits");
    await act(async () => {
      void latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.commitsLoading === true);

    await act(async () => {
      await latest?.selectDiffSource("head");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.commitsLoading).toBe(false);

    await releaseHold(releaseCommits);
    expect(latest?.state.diffCommits).toBeNull();
    expect(latest?.state.commitsLoading).toBe(false);
  });

  it("clears a branch-list spinner left loading when its workspace is revisited", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // The Branch list is still out when the file list and diff have opened.
    const releaseBranches = holdNext("fs_branches");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(
      () => latest?.state.branchesLoading === true && latest?.state.diff?.path === "a.ts",
    );

    const home = workspace.path;
    await switchWorkspace(`${home}-other`);
    await switchWorkspace(home);

    // Nothing is in flight for the restored workspace, so its cached spinner
    // must not claim otherwise.
    expect(latest?.state.branchesLoading).toBe(false);
    await releaseHold(releaseBranches);
    expect(latest?.state.branchesLoading).toBe(false);
    expect(latest?.state.diffBranches).toBeNull();
  });

  it("clears the diff spinner when the connection drops", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    failNext("fs_diff");
    await act(async () => {
      await latest?.openDiff("a.ts", "head");
    });
    await waitFor(() => latest?.state.diffError !== null);
    expect(latest?.state.diffLoading).toBe(false);
    expect(latest?.state.diff).toBeNull();
    await act(async () => state.missed?.());
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.diffError).toBeNull();
  });

  it("clears the changed-file spinner when the connection drops", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    failNext("fs_diff_files");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesError !== null);
    expect(latest?.state.filesLoading).toBe(false);
    expect(latest?.state.diffLoading).toBe(false);
  });

  it("clears the commit-list spinner when the connection drops", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    failNext("fs_diff_commits");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.commitsError !== null);
    expect(latest?.state.commitsLoading).toBe(false);
    expect(latest?.state.diffLoading).toBe(false);
  });

  it("clears the branch-list spinner when the connection drops", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // Keep the file list out of the way: no later diff request may clear the
    // branch spinner on the failed read's behalf.
    const releaseFiles = holdNext("fs_diff_files");
    failNext("fs_branches");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.branchesError !== null);
    expect(latest?.state.branchesLoading).toBe(false);
    await releaseHold(releaseFiles);
  });

  it.each(["head", "agent", "branch", "commit"] as const)(
    "clears the %s spinner when the workspace changes mid-load",
    async (source) => {
      workspace.threadId = "th_1" as ThreadId;
      workspace.turnId = "turn_1" as TurnId;
      await mount();
      await waitFor(() => latest?.active?.path === "a.ts");

      const release = holdNext("fs_diff");
      await act(async () => {
        if (source === "commit") {
          void latest?.setDiffCommit("commit-1");
        } else {
          void latest?.openDiff("a.ts", source);
        }
      });
      await waitFor(() => latest?.state.diffLoading === true);

      await switchWorkspace(`${workspace.path}-other`);
      expect(latest?.state.diffLoading).toBe(false);
      expect(latest?.state.diff).toBeNull();

      await releaseHold(release);
      expect(latest?.state.diffLoading).toBe(false);
      expect(latest?.state.diff).toBeNull();
    },
  );
});

describe("a superseded diff never shows under a newer choice", () => {
  /** Loads a HEAD diff and then starts a held Branch diff for another file. */
  async function startHeldBranchDiff(): Promise<() => void> {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.openDiff("a.ts", "head");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");

    const releaseDiff = holdNext("fs_diff");
    await act(async () => {
      void latest?.openDiff("b.ts", "branch");
    });
    await waitFor(() => latest?.state.diffLoading === true);
    // The previous file's body is still held in state while its replacement
    // loads; only a newer scope choice has to take it off the screen.
    expect(latest?.state.diff?.path).toBe("a.ts");
    return releaseDiff;
  }

  it("clears the held body when the base changes", async () => {
    const releaseDiff = await startHeldBranchDiff();

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffBase("feature");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    // a.ts-vs-main must not stay readable under b.ts and "feature".
    expect(latest?.state.diff).toBeNull();
    expect(latest?.state.diffPath).toBe("b.ts");

    await releaseHold(releaseFiles);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "feature" });

    // The abandoned read never paints over the newer comparison.
    await releaseHold(releaseDiff);
    expect(latest?.state.diff?.path).toBe("b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "feature" });
  });

  it("clears the held body when the commit changes", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-1" });

    const releaseDiff = holdNext("fs_diff");
    await act(async () => {
      void latest?.openDiff("b.ts", "commit", { commit: "commit-2" });
    });
    await waitFor(() => latest?.state.diffLoading === true);
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-1" });

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffCommit("commit-2");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diff).toBeNull();

    await releaseHold(releaseFiles);
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-2" });

    await releaseHold(releaseDiff);
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-2" });
  });

  it("clears the held body when the lists refresh", async () => {
    const releaseDiff = await startHeldBranchDiff();

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.refreshDiffLists();
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diff).toBeNull();

    await releaseHold(releaseFiles);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "main" });

    await releaseHold(releaseDiff);
    expect(latest?.state.diff?.path).toBe("b.ts");
  });
});

describe("a tab switch follows the scope being loaded, not the one before it", () => {
  it("re-lists Commits re-entered with a held commit list", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "base");

    // Back to Commits with a slow commit list: the commit and the Branch file
    // list from before are still in state while it loads.
    const releaseCommits = holdNext("fs_diff_commits");
    await act(async () => {
      void latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.commitsLoading === true);
    expect(latest?.state.diffCommit).toBe("commit-1");
    expect(latest?.state.diffFiles?.against.kind).toBe("base");

    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await releaseHold(releaseCommits);
    await waitFor(() => latest?.state.diff?.path === "b.ts");

    const fileLists = state.requests.filter((request) => request.type === "fs_diff_files");
    expect(fileLists.at(-1)?.against).toEqual({ kind: "commit", sha: "commit-1" });
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "commit", sha: "commit-1" });
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-1" });
    expect(latest?.state.commitsLoading).toBe(false);
  });

  it("keeps a newly chosen base when the tab changes while its list loads", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diffBase === "main" && latest?.state.diff !== null);

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffBase("feature");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    await releaseHold(releaseFiles);

    expect(latest?.state.diffBase).toBe("feature");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "feature" });
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "base", base: "feature" });
  });
});

describe("a refreshed commit list is not dropped by a tab switch", () => {
  it("re-lists the same commit when the tab changes during a refresh", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");

    // The commit and its file list on screen match; only the refresh of the
    // commit list is out.
    const releaseCommits = holdNext("fs_diff_commits");
    await act(async () => {
      void latest?.refreshDiffLists();
    });
    await waitFor(() => latest?.state.commitsLoading === true);
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "commit", sha: "commit-1" });

    const commitReads = state.requests.filter(
      (request) => request.type === "fs_diff_commits",
    ).length;
    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await releaseHold(releaseCommits);
    await waitFor(() => latest?.state.diff?.path === "b.ts");

    // The follow asked for the commit list again instead of dropping the
    // refresh, and nothing is left loading.
    expect(state.requests.filter((request) => request.type === "fs_diff_commits")).toHaveLength(
      commitReads + 1,
    );
    expect(latest?.state.commitsLoading).toBe(false);
    expect(latest?.state.diffCommits).not.toBeNull();
  });
});

describe("a tab the pane already shows needs no read", () => {
  it("skips a follow to the file that is open with no list out", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts" && !latest?.state.filesLoading);

    const before = state.requests.length;
    await act(async () => {
      await latest?.followDiffTab("a.ts");
    });
    await flush();
    expect(state.requests).toHaveLength(before);
  });
});

describe("a new comparison takes the finished body off the screen", () => {
  it("clears a loaded Branch diff when the base changes", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff !== null && !latest?.state.diffLoading);

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffBase("feature");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diff).toBeNull();
    await releaseHold(releaseFiles);
  });

  it("clears a loaded commit diff when the commit changes", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff !== null && !latest?.state.diffLoading);

    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffCommit("commit-2");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diff).toBeNull();
    await releaseHold(releaseFiles);
  });
});

describe("a stale branch reply leaves its newer load alone", () => {
  it("keeps the newer spinner and paints only the newer list", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    const releaseOlder = holdNext("fs_branches");
    const releaseNewer = holdNext("fs_branches");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(
      () => state.requests.filter((request) => request.type === "fs_branches").length === 1,
    );

    // A second read of the picker's list starts while the first is still out.
    state.branches = { branches: ["main", "newer"], default_base: "main" };
    await act(async () => {
      void latest?.fetchBranches();
    });
    await waitFor(
      () => state.requests.filter((request) => request.type === "fs_branches").length === 2,
    );
    expect(latest?.state.branchesLoading).toBe(true);

    // The older reply lands first. The newer read owns the spinner and the
    // list, so the older answer must neither stop the spinner nor paint.
    await releaseHold(releaseOlder);
    expect(latest?.state.branchesLoading).toBe(true);
    expect(latest?.state.diffBranches).toBeNull();

    await releaseHold(releaseNewer);
    expect(latest?.state.branchesLoading).toBe(false);
    expect(latest?.state.diffBranches?.branches).toEqual(["main", "newer"]);
  });
});

describe("a tab switch keeps an empty commit range empty", () => {
  it("re-lists the range instead of asking for a commit it no longer has", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");

    // The range emptied out since the list was read, so the refresh clears the
    // commit that was selected from the older list.
    state.commits = { ...state.commits, commits: [] };
    await act(async () => {
      await latest?.refreshDiffLists();
    });
    expect(latest?.state.diffCommit).toBeNull();
    expect(latest?.state.diffError).toBeNull();

    // Switching tabs on the empty range must re-read the list: opening a
    // commit scope with no commit would answer with an error about a missing
    // sha instead of the range's own empty state.
    const diffs = state.requests.filter((request) => request.type === "fs_diff").length;
    await act(async () => {
      await latest?.followDiffTab("b.ts");
    });
    await flush();
    expect(latest?.state.diffError).toBeNull();
    expect(state.requests.filter((request) => request.type === "fs_diff")).toHaveLength(diffs);
    expect(latest?.state.diffCommit).toBeNull();
    expect(latest?.state.diffPath).toBeNull();
  });
});

describe("a follow re-reads a branch list that never arrived", () => {
  it("asks for the failed list once when the tab switches", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // The picker's list fails and the first file list is still out, so the
    // follow has to take over the load.
    const releaseFiles = holdNext("fs_diff_files");
    failNext("fs_branches");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.branchesError !== null);
    expect(latest?.state.diffBranches).toBeNull();
    expect(latest?.state.branchesLoading).toBe(false);
    expect(latest?.state.filesLoading).toBe(true);

    // The picker has no list to offer; the follow reads it again, exactly once,
    // so the base picker recovers without a manual refresh.
    state.requests = [];
    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    await releaseHold(releaseFiles);
    expect(state.requests.filter((request) => request.type === "fs_branches")).toHaveLength(1);
    expect(latest?.state.diffBranches?.branches).toEqual(["main", "feature"]);
    expect(latest?.state.branchesError).toBeNull();
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "main" });
  });
});

describe("a tab switch during a held commit file list", () => {
  it("opens the new tab's files and drops the older list", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-1" });

    // The picker moves to commit-2, and its file list is held back.
    state.commits = {
      ...state.commits,
      commits: [
        {
          sha: "commit-2",
          short_sha: "c2",
          subject: "second",
          author: "you",
          authored_at: "2026-03-04T12:03:00Z",
        },
        ...state.commits.commits,
      ],
    };
    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffCommit("commit-2");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    // The person moves to another tab before it lands.
    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-2" });
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "commit", sha: "commit-2" });

    // The held list for a.ts belongs to the request the follow replaced; it
    // must not paint its own file list or open a.ts over the tab on screen.
    await releaseHold(releaseFiles);
    await flush();
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "commit", sha: "commit-2" });
    expect(latest?.state.diff?.path).toBe("b.ts");
    expect(latest?.state.diffPath).toBe("b.ts");
    expect(latest?.state.filesLoading).toBe(false);
  });
});

describe("a resumed review yields to a newer tab switch", () => {
  it("opens the tab switched back to, and drops the held replies", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // Branch is started for a.ts and its file list is held.
    const releaseFirst = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    // The person leaves for another workspace mid-load.
    const home = workspace.path;
    await switchWorkspace(`${home}-other`);

    // Coming back resumes the review for a.ts, and that read is held too.
    const releaseResumed = holdNext("fs_diff_files");
    await switchWorkspace(home);
    await waitFor(() => latest?.state.filesLoading === true);

    // A tab switch to b.ts reads its list while the resumed one is still out.
    const listReads = () =>
      state.requests.filter((request) => request.type === "fs_diff_files").length;
    const before = listReads();
    const releaseB = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await waitFor(() => listReads() === before + 1);

    // Back to a.ts: the resume's note names a.ts, but it belongs to the older
    // request, so it must not swallow this switch. Without the generation
    // check the follow would return here and no reply would ever open a.ts.
    await act(async () => {
      void latest?.followDiffTab("a.ts");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "main" });

    // The three held replies belong to requests the switch replaced. The b.ts
    // one would open b.ts if it were applied; a.ts must stay on screen.
    const diffs = state.requests.filter((request) => request.type === "fs_diff").length;
    await releaseHold(releaseB);
    await releaseHold(releaseResumed);
    await releaseHold(releaseFirst);
    expect(latest?.state.diff?.path).toBe("a.ts");
    expect(latest?.state.diffPath).toBe("a.ts");
    expect(latest?.state.diffFiles?.against).toEqual({ kind: "base", base: null });
    expect(latest?.state.filesLoading).toBe(false);
    expect(state.requests.filter((request) => request.type === "fs_diff")).toHaveLength(diffs);
  });
});

describe("a direct open replaces the finished list's file", () => {
  it("resumes the file being opened, not the one the list was read for", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // Branch is read for a.ts and its diff lands.
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");

    // The list is on screen, so a tab switch opens b.ts directly; that read is
    // held back.
    const releaseDiff = holdNext("fs_diff");
    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    await waitFor(() => latest?.state.diffLoading === true);
    expect(latest?.state.diffPath).toBe("b.ts");

    // The person leaves mid-read and comes back. The open was for b.ts, so the
    // resume must open b.ts; the finished list's file (a.ts) is history.
    const home = workspace.path;
    await switchWorkspace(`${home}-other`);
    await releaseHold(releaseDiff);
    await switchWorkspace(home);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    await flush();
    expect(latest?.state.diffPath).toBe("b.ts");
    expect(latest?.state.diff?.path).toBe("b.ts");
  });
});

describe("a base change keeps the tab a pending review was started for", () => {
  it("reopens that tab after a round-trip and reads its list once", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts" && !latest?.state.filesLoading);

    // The pane is closed while the person moves to b.ts and picks Branch: the
    // load is for b.ts, but `diffPath` still names a.ts until it lands.
    await act(async () => {
      latest?.openFile("b.ts");
    });
    await waitFor(() => latest?.active?.path === "b.ts");
    const releaseTabLoad = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diffPath).toBe("a.ts");

    // The base changes before that list lands; its own list is held too.
    const releaseBase = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffBase("feature");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    // Leave mid-read and come back. The resumed read reopens b.ts, the file the
    // base change was started for, and the tab follow leaves its read alone.
    const home = workspace.path;
    await switchWorkspace(`${home}-other`);
    state.requests = [];
    const listReads = () =>
      state.requests.filter((request) => request.type === "fs_diff_files").length;
    const releaseResume = holdNext("fs_diff_files");
    await switchWorkspace(home);
    await waitFor(() => latest?.state.filesLoading === true);
    expect(listReads()).toBe(1);

    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    expect(listReads()).toBe(1);

    await releaseHold(releaseResume);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diffPath).toBe("b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "feature" });

    // The two earlier reads belong to requests the round-trip replaced.
    await releaseHold(releaseBase);
    await releaseHold(releaseTabLoad);
    expect(latest?.state.diff?.path).toBe("b.ts");
    expect(listReads()).toBe(1);
  });
});

describe("a refresh keeps the tab a pending review was started for", () => {
  it("reopens that tab after a round-trip and reads its list once", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts" && !latest?.state.filesLoading);

    // The pane is closed while the person moves to b.ts and picks Branch: the
    // load is for b.ts, but `diffPath` still names a.ts until it lands.
    await act(async () => {
      latest?.openFile("b.ts");
    });
    await waitFor(() => latest?.active?.path === "b.ts");
    const releaseTabLoad = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diffPath).toBe("a.ts");

    // The Refresh button stays enabled while that list is out, and it is
    // pressed before the reply lands; its own list is held too.
    const releaseRefresh = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.refreshDiffLists();
    });
    await waitFor(() => latest?.state.filesLoading === true);

    // Leave mid-read and come back. The resumed read reopens b.ts, the file the
    // refresh was started for, and the tab follow leaves its read alone.
    const home = workspace.path;
    await switchWorkspace(`${home}-other`);
    state.requests = [];
    const listReads = () =>
      state.requests.filter((request) => request.type === "fs_diff_files").length;
    const releaseResume = holdNext("fs_diff_files");
    await switchWorkspace(home);
    await waitFor(() => latest?.state.filesLoading === true);
    expect(listReads()).toBe(1);

    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    expect(listReads()).toBe(1);

    await releaseHold(releaseResume);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diffPath).toBe("b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "base", base: "main" });

    // The two earlier reads belong to requests the round-trip replaced.
    await releaseHold(releaseRefresh);
    await releaseHold(releaseTabLoad);
    expect(latest?.state.diff?.path).toBe("b.ts");
    expect(listReads()).toBe(1);
  });
});

describe("a commit change keeps the tab a pending review was started for", () => {
  it("reopens that tab after a round-trip and reads its lists once", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diff?.against?.kind === "commit");

    // The pane is closed while the person moves to b.ts and picks Commits: the
    // commit list is for b.ts, but `diffPath` still names a.ts.
    await act(async () => {
      latest?.openFile("b.ts");
    });
    await waitFor(() => latest?.active?.path === "b.ts");
    const releaseTabFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.filesLoading === true);
    expect(latest?.state.diffPath).toBe("a.ts");
    // The commit list landed, so the picker is enabled: only the file list for
    // b.ts is still out.
    expect(latest?.state.commitsLoading).toBe(false);
    expect(latest?.state.diffCommits?.commits[0]?.sha).toBe("commit-1");

    // The file list is still out and the person changes the commit while it
    // is: that list was for b.ts, so the change must keep b.ts.
    state.commits = {
      ...state.commits,
      commits: [
        {
          sha: "commit-2",
          short_sha: "c2",
          subject: "second",
          author: "you",
          authored_at: "2026-03-04T12:03:00Z",
        },
        ...state.commits.commits,
      ],
    };
    const releaseCommit = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.setDiffCommit("commit-2");
    });
    await waitFor(() => latest?.state.filesLoading === true);

    // Leave mid-read and come back. The resumed read reopens b.ts with the new
    // commit, and the tab follow leaves its lists alone.
    const home = workspace.path;
    await switchWorkspace(`${home}-other`);
    state.requests = [];
    const commitReads = () =>
      state.requests.filter((request) => request.type === "fs_diff_commits").length;
    const fileReads = () =>
      state.requests.filter((request) => request.type === "fs_diff_files").length;
    const releaseResumeCommits = holdNext("fs_diff_commits");
    await switchWorkspace(home);
    await waitFor(() => latest?.state.commitsLoading === true);
    expect(commitReads()).toBe(1);

    await act(async () => {
      void latest?.followDiffTab("b.ts");
    });
    expect(commitReads()).toBe(1);

    await releaseHold(releaseResumeCommits);
    await waitFor(() => latest?.state.diff?.path === "b.ts");
    expect(latest?.state.diffPath).toBe("b.ts");
    expect(latest?.state.diff?.against).toEqual({ kind: "commit", sha: "commit-2" });
    expect(commitReads()).toBe(1);
    expect(fileReads()).toBe(1);

    // The two earlier reads belong to requests the round-trip replaced.
    await releaseHold(releaseCommit);
    await releaseHold(releaseTabFiles);
    expect(latest?.state.diff?.path).toBe("b.ts");
    expect(commitReads()).toBe(1);
    expect(fileReads()).toBe(1);
  });
});

describe("a workspace change advances the branch generation", () => {
  it("ignores the previous workspace's branch list and file list", async () => {
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");

    // A distinctive branch list for the workspace the pane is about to leave.
    state.branches = { branches: ["old-only"], default_base: "old-only" };
    const releaseBranches = holdNext("fs_branches");
    const releaseFiles = holdNext("fs_diff_files");
    await act(async () => {
      void latest?.selectDiffSource("branch");
    });
    await waitFor(
      () => latest?.state.branchesLoading === true && latest?.state.filesLoading === true,
    );

    await switchWorkspace(`${workspace.path}-other`);
    expect(latest?.state.branchesLoading).toBe(false);
    expect(latest?.state.filesLoading).toBe(false);

    // Both replies belong to the workspace the person left.
    await releaseHold(releaseBranches);
    await releaseHold(releaseFiles);
    expect(latest?.state.diffBranches).toBeNull();
    expect(latest?.state.diffFiles).toBeNull();
    expect(latest?.state.diffBase).toBeNull();
    expect(state.requests.filter((request) => request.type === "fs_diff")).toHaveLength(0);
  });
});

describe("the IDE remembers only a few workspaces whole", () => {
  it("drops the file contents of a workspace left long ago, keeps its unsaved edits, and reads the rest again", async () => {
    const first = workspace.path;
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts" && latest.active.loading === false);
    await act(async () => latest?.openFile("b.ts"));
    await waitFor(
      () => latest?.state.tabs.tabs.find((tab) => tab.path === "b.ts")?.loading === false,
    );
    await act(async () => latest?.setTabContent("a.ts", "my unsaved edit\n"));
    await act(async () => latest?.activateTab("b.ts"));

    // Visit more workspaces than are kept whole.
    for (let index = 0; index < IDE_WORKSPACES_FULL + 1; index += 1) {
      await switchWorkspace(`${first}-other-${index}`);
      await waitFor(() => latest?.state.listings[""] !== undefined);
    }
    const cache = ideCacheForTests();
    const left = cache.get(`host_1\u0000${first}`);
    expect(left?.listings).toEqual({});
    expect(left?.tabs.tabs.find((tab) => tab.path === "b.ts")?.content).toBe("");
    expect(left?.tabs.tabs.find((tab) => tab.path === "a.ts")?.content).toBe("my unsaved edit\n");

    state.requests = [];
    await switchWorkspace(first);
    await waitFor(
      () => latest?.state.tabs.tabs.find((tab) => tab.path === "b.ts")?.content === "b.ts\n",
    );
    expect(latest?.state.tabs.activePath).toBe("b.ts");
    expect(latest?.state.tabs.tabs.find((tab) => tab.path === "a.ts")?.content).toBe(
      "my unsaved edit\n",
    );
    // Each file is read once, the one in front first.
    expect(state.requests.filter((request) => request.type === "fs_read")).toEqual([
      expect.objectContaining({ path: "b.ts" }),
      expect.objectContaining({ path: "a.ts" }),
    ]);
  });
});

describe("a review left long ago comes back on return", () => {
  /** Visits enough other workspaces that `home` keeps only its tabs. */
  async function evict(home: string): Promise<void> {
    for (let index = 0; index < IDE_WORKSPACES_FULL + 1; index += 1) {
      await switchWorkspace(`${home}-away-${index}`);
      await waitFor(() => latest?.state.listings[""] !== undefined);
    }
    expect(ideCacheForTests().get(`host_1\u0000${home}`)?.diff).toBeNull();
  }

  it("reads the open diff again", async () => {
    const home = workspace.path;
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.openDiff("a.ts", "head");
    });
    await waitFor(() => latest?.state.diff?.path === "a.ts");

    await evict(home);
    state.requests = [];
    await switchWorkspace(home);
    await waitFor(() => latest?.state.diff?.path === "a.ts");
    expect(state.requests.filter((request) => request.type === "fs_diff")).toHaveLength(1);
  });

  it("reads the Branch review's lists and diff again", async () => {
    const home = workspace.path;
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("branch");
    });
    await waitFor(() => latest?.state.diffFiles !== null && latest?.state.diff !== null);

    await evict(home);
    state.requests = [];
    await switchWorkspace(home);
    await waitFor(() => latest?.state.diffFiles !== null && latest?.state.diff !== null);
    const types = state.requests.map((request) => request.type);
    expect(types).toContain("fs_diff_files");
    expect(types).toContain("fs_branches");
    expect(types).toContain("fs_diff");
    expect(latest?.state.diffSource).toBe("branch");
  });

  it("reads the Commits review's list again", async () => {
    const home = workspace.path;
    await mount();
    await waitFor(() => latest?.active?.path === "a.ts");
    await act(async () => {
      await latest?.selectDiffSource("commit");
    });
    await waitFor(() => latest?.state.diffCommits !== null && latest?.state.diff !== null);

    await evict(home);
    state.requests = [];
    await switchWorkspace(home);
    await waitFor(() => latest?.state.diffCommits !== null && latest?.state.diff !== null);
    expect(state.requests.map((request) => request.type)).toContain("fs_diff_commits");
    expect(latest?.state.diffSource).toBe("commit");
  });
});

describe("a file keeps its own line endings", () => {
  /** What the editor reports for a buffer: CodeMirror joins lines with LF. */
  function editorText(text: string): string {
    return text.replace(/\r\n?/g, "\n");
  }

  function tab(path: string) {
    return latest?.state.tabs.tabs.find((entry) => entry.path === path);
  }

  async function openCrlf(content: string): Promise<void> {
    state.files["a.ts"] = content;
    await mount();
    await waitFor(() => tab("a.ts")?.loading === false);
    // The editor reports nothing on open; this guards a stray echo of the LF
    // text it shows, which must not make the tab unsaved either.
    await act(async () => latest?.setTabContent("a.ts", editorText(content)));
  }

  it("opens a CRLF file as unchanged", async () => {
    await openCrlf("one\r\ntwo\r\n");
    expect(tab("a.ts")?.content).toBe("one\r\ntwo\r\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  it("opens a file with mixed endings as unchanged", async () => {
    await openCrlf("one\r\ntwo\nthree\r\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  it("saves an edited CRLF file with CRLF", async () => {
    await openCrlf("one\r\ntwo\r\n");
    await act(async () => latest?.setTabContent("a.ts", "one\ntwo!\n"));
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
    await act(async () => {
      await latest?.saveTab("a.ts");
    });
    const write = state.requests.find((request) => request.type === "fs_write");
    expect(write?.content).toBe("one\r\ntwo!\r\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  it("is unchanged again once an edit to a mixed file is undone", async () => {
    await openCrlf("one\r\ntwo\nthree\r\n");
    await act(async () => latest?.setTabContent("a.ts", "one\ntwo\nthree!\n"));
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
    await act(async () => latest?.setTabContent("a.ts", "one\ntwo\nthree\n"));
    expect(tab("a.ts")?.content).toBe("one\r\ntwo\nthree\r\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  it("shows an agent's edit to an open CRLF file", async () => {
    await openCrlf("one\r\n");
    state.files["a.ts"] = "one\r\nagent\r\n";
    await act(async () => {
      for (const listener of state.listeners) {
        listener({
          event: {
            type: "fs_changed",
            workspace: workspace.path,
            path: "a.ts",
            change: "modified",
            at: "2026-12-17T00:00:00Z",
          },
        });
      }
    });
    await waitFor(() => tab("a.ts")?.content === "one\r\nagent\r\n");
    expect(latest?.state.external["a.ts"]).toBeUndefined();
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });
});

describe("watcher batches and searches (ADR-209)", () => {
  function tab(path: string) {
    return latest?.state.tabs.tabs.find((entry) => entry.path === path);
  }

  function emit(event: unknown): void {
    for (const listener of state.listeners) listener({ event });
  }

  function batch(changes: Array<{ path: string; change: string }>, rescan: boolean) {
    return {
      type: "fs_changed_batch",
      workspace: workspace.path,
      changes,
      rescan,
      at: "2026-12-19T00:00:00Z",
    };
  }

  async function openA(content: string): Promise<void> {
    state.files["a.ts"] = content;
    await mount();
    await waitFor(() => tab("a.ts")?.loading === false);
  }

  it("re-reads an open file named in a batch", async () => {
    await openA("one\n");
    state.files["a.ts"] = "two\n";
    await act(async () =>
      emit(
        batch(
          [
            { path: "elsewhere.ts", change: "created" },
            { path: "a.ts", change: "modified" },
          ],
          false,
        ),
      ),
    );
    await waitFor(() => tab("a.ts")?.content === "two\n");
  });

  it("marks an edited file named in a batch as changed outside", async () => {
    await openA("one\n");
    await act(async () => latest?.setTabContent("a.ts", "mine\n"));
    await act(async () => emit(batch([{ path: "a.ts", change: "deleted" }], false)));
    await waitFor(() => latest?.state.external["a.ts"] === "deleted");
    expect(tab("a.ts")?.content).toBe("mine\n");
  });

  it("re-reads open files after a rescan and keeps an edited one's text", async () => {
    await openA("one\n");
    state.files["a.ts"] = "two\n";
    await act(async () => emit(batch([], true)));
    await waitFor(() => tab("a.ts")?.content === "two\n");

    // The file under the edit is the one it was typed against: nothing to say.
    await act(async () => latest?.setTabContent("a.ts", "mine\n"));
    await act(async () => emit(batch([], true)));
    await flush();
    expect(latest?.state.external["a.ts"]).toBeUndefined();

    state.files["a.ts"] = "three\n";
    await act(async () => emit(batch([], true)));
    await waitFor(() => latest?.state.external["a.ts"] === "modified");
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
  });

  /** The connection was replaced and the workspace is watched again. */
  async function watchedAgain(): Promise<void> {
    await act(async () => state.missed?.());
    await flush();
  }

  it("shows what changed while the connection was away", async () => {
    await openA("one\n");
    await act(async () => latest?.openFile("b.ts"));
    await waitFor(() => tab("b.ts")?.loading === false);
    await act(async () => latest?.setTabContent("b.ts", "mine\n"));
    state.files["a.ts"] = "agent\n";
    state.files["b.ts"] = "agent too\n";
    await watchedAgain();
    await waitFor(() => tab("a.ts")?.content === "agent\n");
    await waitFor(() => latest?.state.external["b.ts"] === "modified");
    expect(tab("b.ts")?.content).toBe("mine\n");
    expect(latest?.active?.path).toBe("b.ts");
  });

  it("shows what changed while the IDE was closed", async () => {
    await openA("one\n");
    await act(async () => latest?.openFile("b.ts"));
    await waitFor(() => tab("b.ts")?.loading === false);
    await act(async () => latest?.setTabContent("b.ts", "mine\n"));
    for (const root of roots) act(() => root.unmount());
    roots = [];
    state.files["a.ts"] = "agent\n";
    state.files["b.ts"] = "agent too\n";
    await mount();
    await waitFor(() => tab("a.ts")?.content === "agent\n");
    await waitFor(() => latest?.state.external["b.ts"] === "modified");
    expect(tab("b.ts")?.content).toBe("mine\n");
    expect(latest?.active?.path).toBe("b.ts");
  });

  it("leaves a file as it is when a rescan cannot read it", async () => {
    await openA("one\n");
    failNext("fs_read");
    await watchedAgain();
    expect(tab("a.ts")?.error).toBeNull();
    expect(tab("a.ts")?.content).toBe("one\n");

    await act(async () => latest?.setTabContent("a.ts", "mine\n"));
    failNext("fs_read");
    await watchedAgain();
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(latest?.state.external["a.ts"]).toBeUndefined();
  });

  it("lists open folders again, closes one that is gone and forgets closed ones", async () => {
    state.folders = { src: ["x.ts"], old: ["y.ts"], shut: ["z.ts"] };
    await openA("one\n");
    for (const folder of ["src", "old", "shut"]) {
      await act(async () => latest?.toggleDirectory(folder));
      await waitFor(() => latest?.state.listings[folder] !== undefined);
    }
    await act(async () => latest?.toggleDirectory("shut"));

    state.folders = { src: ["x.ts", "new.ts"], old: null, shut: ["z.ts"] };
    state.requests = [];
    await watchedAgain();
    await waitFor(() => latest?.state.listings.src?.entries.length === 2);
    await waitFor(() => latest?.state.expanded.old === undefined);
    expect(latest?.state.expanded).toEqual({ src: true });
    expect(Object.keys(latest?.state.listings ?? {}).sort()).toEqual(["", "src"]);
    expect(latest?.state.treeError).toBeNull();
    const listed = state.requests.filter((request) => request.type === "fs_list");
    expect(listed.map((request) => request.path).sort()).toEqual(["", "old", "src"]);
  });

  it("runs one more rescan for all those asked for during another", async () => {
    await openA("one\n");
    state.requests = [];
    const release = holdNext("fs_read");
    await act(async () => state.missed?.());
    await act(async () => state.missed?.());
    await act(async () => emit(batch([], true)));
    const reads = () => state.requests.filter((request) => request.type === "fs_read").length;
    expect(reads()).toBe(1);
    await releaseHold(release);
    await waitFor(() => reads() === 2);
    await flush();
    expect(reads()).toBe(2);
  });

  async function openBoth(): Promise<void> {
    await openA("one\n");
    await act(async () => latest?.openFile("b.ts"));
    await waitFor(() => tab("b.ts")?.loading === false);
    expect(latest?.active?.path).toBe("b.ts");
  }

  it("re-reads a background tab without bringing it to the front", async () => {
    await openBoth();
    state.files["a.ts"] = "agent\n";
    await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
    await waitFor(() => tab("a.ts")?.content === "agent\n");
    expect(latest?.active?.path).toBe("b.ts");
    state.files["a.ts"] = "again\n";
    await act(async () => emit(batch([], true)));
    await waitFor(() => tab("a.ts")?.content === "again\n");
    expect(latest?.active?.path).toBe("b.ts");
  });

  it("keeps what was typed while a reread was out, and says the file changed", async () => {
    await openA("one\n");
    const revision = tab("a.ts")?.diskRevision;
    state.files["a.ts"] = "agent\n";
    const release = holdNext("fs_read");
    await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
    await act(async () => latest?.setTabContent("a.ts", "typed\n"));
    await releaseHold(release);
    expect(tab("a.ts")?.content).toBe("typed\n");
    expect(tab("a.ts")?.diskRevision).toBe(revision);
    expect(latest?.state.external["a.ts"]).toBe("modified");

    // Reload is the person's own choice, so it still replaces the edit.
    await act(async () => latest?.reload("a.ts"));
    await waitFor(() => tab("a.ts")?.content === "agent\n");
    expect(latest?.state.external["a.ts"]).toBeUndefined();
  });

  it("keeps what was typed when the reread fails", async () => {
    await openA("one\n");
    const release = holdNext("fs_read");
    failNext("fs_read");
    await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
    await act(async () => latest?.setTabContent("a.ts", "typed\n"));
    await releaseHold(release);
    expect(tab("a.ts")?.error).toBeNull();
    expect(tab("a.ts")?.content).toBe("typed\n");
    expect(latest?.state.external["a.ts"]).toBe("modified");
  });

  it("never applies a reply to another workspace's file of the same name", async () => {
    const home = workspace.path;
    await openA("home\n");
    state.files["a.ts"] = "home, by the agent\n";
    const release = holdNext("fs_read");
    await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
    state.files["a.ts"] = "away\n";
    await switchWorkspace(`${home}-away`);
    await waitFor(() => tab("a.ts")?.content === "away\n");
    state.files["a.ts"] = "home, by the agent\n";
    await releaseHold(release);
    expect(tab("a.ts")?.content).toBe("away\n");
    await switchWorkspace(home);
    expect(tab("a.ts")?.content).toBe("home, by the agent\n");
  });

  it("bases a second save on what the first one wrote", async () => {
    await openA("one\n");
    await act(async () => latest?.setTabContent("a.ts", "two\n"));
    const release = holdNext("fs_write");
    let first: Promise<boolean> | undefined;
    let second: Promise<boolean> | undefined;
    await act(async () => {
      first = latest?.saveTab("a.ts");
    });
    await act(async () => latest?.setTabContent("a.ts", "three\n"));
    await act(async () => {
      second = latest?.saveTab("a.ts");
    });
    const writes = () => state.requests.filter((request) => request.type === "fs_write");
    expect(writes()).toHaveLength(1);
    const etag = `etag-written-${state.requests.length}`;
    await releaseHold(release);
    await act(async () => {
      await Promise.all([first, second]);
    });
    expect(writes().map((request) => [request.content, request.base_etag])).toEqual([
      ["two\n", "etag-a.ts"],
      ["three\n", etag],
    ]);
    expect(latest?.state.conflict).toBeNull();
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  it("a second save after a failed one still starts from the file on disk", async () => {
    await openA("one\n");
    await act(async () => latest?.setTabContent("a.ts", "two\n"));
    const release = holdNext("fs_write");
    failNext("fs_write");
    let first: Promise<unknown> | undefined;
    let second: Promise<boolean> | undefined;
    await act(async () => {
      first = latest?.saveTab("a.ts").catch((error: unknown) => error);
    });
    await act(async () => latest?.setTabContent("a.ts", "three\n"));
    await act(async () => {
      second = latest?.saveTab("a.ts");
    });
    await releaseHold(release);
    await act(async () => {
      await second;
    });
    expect(await first).toBeInstanceOf(Error);
    expect(
      state.requests
        .filter((request) => request.type === "fs_write")
        .map((request) => request.base_etag),
    ).toEqual(["etag-a.ts", "etag-a.ts"]);
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
  });

  describe("a save that is not confirmed", () => {
    const content = () => tab("a.ts")?.content;
    const dirty = () => isDirtyTab(tab("a.ts") ?? null);

    /** Types `text`, and starts a save of it that waits for the returned release. */
    async function saveHeld(text: string): Promise<{
      release: () => void;
      saved: Promise<unknown>;
    }> {
      await act(async () => latest?.setTabContent("a.ts", text));
      const release = holdNext("fs_write");
      let saved: Promise<unknown> = Promise.resolve();
      await act(async () => {
        saved = (latest?.saveTab("a.ts") ?? saved).catch((error: unknown) => error);
      });
      return { release, saved };
    }

    it("closes a tab only once its latest text is on disk", async () => {
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      let closed: boolean | undefined;
      await act(async () => {
        closed = await latest?.saveAndCloseTab("a.ts");
      });
      expect(closed).toBe(true);
      expect(tab("a.ts")).toBeUndefined();
      expect(state.files["a.ts"]).toBe("two\n");
    });

    it("keeps the latest text when the save before it meets a conflict", async () => {
      await openA("one\n");
      state.conflicts = ["theirs\n"];
      const { release, saved } = await saveHeld("two\n");
      await act(async () => latest?.setTabContent("a.ts", "three\n"));
      let closed: Promise<boolean> | undefined;
      await act(async () => {
        closed = latest?.saveAndCloseTab("a.ts");
      });
      await releaseHold(release);
      expect(await saved).toBe(false);
      expect(await closed).toBe(false);
      expect(content()).toBe("three\n");
      expect(dirty()).toBe(true);
      // The person decides about all they typed, not about the older save.
      expect(latest?.state.conflict).toMatchObject({ mine: "three\n", theirs: "theirs\n" });
      await act(async () => latest?.resolveConflictKeepMine());
      expect(state.files["a.ts"]).toBe("three\n");
      expect(latest?.state.conflict).toBeNull();
      expect(dirty()).toBe(false);
    });

    it("asks again when the file changed once more before Keep mine", async () => {
      await openA("one\n");
      state.conflicts = ["theirs\n", "theirs again\n"];
      await act(async () => latest?.setTabContent("a.ts", "mine\n"));
      await act(async () => {
        expect(await latest?.saveTab("a.ts")).toBe(false);
      });
      await act(async () => latest?.resolveConflictKeepMine());
      expect(latest?.state.conflict).toMatchObject({ mine: "mine\n", theirs: "theirs again\n" });
      expect(dirty()).toBe(true);
      await act(async () => latest?.resolveConflictKeepMine());
      expect(state.files["a.ts"]).toBe("mine\n");
      expect(dirty()).toBe(false);
    });

    it("leaves the tab open when the save fails", async () => {
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      failNext("fs_write");
      await act(async () => {
        await expect(latest?.saveAndCloseTab("a.ts")).rejects.toThrow("offline");
      });
      expect(content()).toBe("two\n");
      expect(dirty()).toBe(true);
    });

    it("counts as unsaved until the answer is there", async () => {
      await openA("one\n");
      failNext("fs_write");
      const { release, saved } = await saveHeld("two\n");
      expect(dirty()).toBe(true);
      // Closing now asks, instead of dropping text that may never land.
      let asked: unknown;
      await act(async () => {
        asked = latest?.requestClose("a.ts");
      });
      expect(asked).toMatchObject({ dirty: true });
      await releaseHold(release);
      expect(await saved).toBeInstanceOf(Error);
      expect(content()).toBe("two\n");
      expect(dirty()).toBe(true);
    });

    it("does not write the same text twice", async () => {
      await openA("one\n");
      const { release, saved } = await saveHeld("two\n");
      let closed: Promise<boolean> | undefined;
      await act(async () => {
        closed = latest?.saveAndCloseTab("a.ts");
      });
      await releaseHold(release);
      expect(await saved).toBe(true);
      expect(await closed).toBe(true);
      expect(state.requests.filter((request) => request.type === "fs_write")).toHaveLength(1);
      expect(tab("a.ts")).toBeUndefined();
    });

    it("stays open when something was typed after the save was asked for", async () => {
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      const release = holdNext("fs_write");
      let closed: Promise<boolean> | undefined;
      await act(async () => {
        closed = latest?.saveAndCloseTab("a.ts");
      });
      await act(async () => latest?.setTabContent("a.ts", "three\n"));
      await releaseHold(release);
      expect(await closed).toBe(true);
      expect(content()).toBe("three\n");
      expect(dirty()).toBe(true);
    });

    it("answers in the workspace it was asked in", async () => {
      const home = workspace.path;
      await openBoth();
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      const release = holdNext("fs_write");
      await act(async () => {
        void latest?.saveAndCloseTab("a.ts");
      });
      await switchWorkspace(`${home}-away`);
      await act(async () => latest?.openFile("a.ts"));
      await waitFor(() => tab("a.ts")?.loading === false);
      await releaseHold(release);
      expect(tab("a.ts"), "the other workspace's file of that name").toBeDefined();
      await switchWorkspace(home);
      expect(tab("a.ts")).toBeUndefined();
    });

    /** Undoes to `text`, saves and closes; what is out is still held. */
    async function undoAndClose(text: string): Promise<{ closed: Promise<unknown> }> {
      await act(async () => latest?.setTabContent("a.ts", text));
      let asked: unknown;
      await act(async () => {
        asked = latest?.requestClose("a.ts");
      });
      expect(asked, "another text may land").toMatchObject({ dirty: true });
      let closed: Promise<unknown> = Promise.resolve();
      await act(async () => {
        closed = (latest?.saveAndCloseTab("a.ts") ?? closed).catch((error: unknown) => error);
      });
      return { closed };
    }

    const writes = () =>
      state.requests
        .filter((request) => request.type === "fs_write")
        .map((request) => [request.content, request.base_etag]);

    it("writes a text again that was undone to while another was on its way", async () => {
      state.checkEtags = true;
      await openA("one\n");
      const { release, saved } = await saveHeld("two\n");
      const { closed } = await undoAndClose("one\n");
      expect(tab("a.ts"), "closes only once it is on disk").toBeDefined();
      await releaseHold(release);
      expect(await saved).toBe(true);
      expect(await closed).toBe(true);
      expect(writes()).toEqual([
        ["two\n", "etag of one\n"],
        ["one\n", "etag of two\n"],
      ]);
      expect(state.files["a.ts"]).toBe("one\n");
      expect(tab("a.ts")).toBeUndefined();
    });

    it("keeps the tab when the text undone to does not land", async () => {
      await openA("one\n");
      const { release } = await saveHeld("two\n");
      const { closed } = await undoAndClose("one\n");
      const second = holdNext("fs_write");
      await releaseHold(release);
      failNext("fs_write");
      await releaseHold(second);
      await closed;
      expect(content()).toBe("one\n");
      expect(dirty()).toBe(true);
    });

    it("stays unsaved when the answer was lost, until the disk is known", async () => {
      state.checkEtags = true;
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      state.loseAnswer = true;
      await act(async () => {
        await expect(latest?.saveTab("a.ts")).rejects.toThrow("offline");
      });
      // It landed all the same, and the person takes it back.
      await act(async () => latest?.setTabContent("a.ts", "one\n"));
      expect(dirty()).toBe(true);
      await act(async () => {
        expect(await latest?.saveTab("a.ts")).toBe(true);
      });
      expect(latest?.state.conflict, "not a conflict with oneself").toBeNull();
      expect(state.files["a.ts"]).toBe("one\n");
      expect(dirty()).toBe(false);
    });

    it("learns from the watcher that a save landed whose answer was lost", async () => {
      state.checkEtags = true;
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      state.loseAnswer = true;
      await act(async () => {
        await expect(latest?.saveTab("a.ts")).rejects.toThrow("offline");
      });
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await flush();
      expect(content()).toBe("two\n");
      expect(dirty()).toBe(false);
      expect(latest?.state.external).toEqual({});
    });

    it("sees somebody else's write that came right after its own", async () => {
      state.checkEtags = true;
      await openA("one\n");
      const { release, saved } = await saveHeld("two\n");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await releaseHold(release);
      expect(await saved).toBe(true);
      expect(content()).toBe("two\n");

      const again = await saveHeld("three\n");
      const read = holdNext("fs_read");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await releaseHold(again.release);
      state.files["a.ts"] = "agent\n";
      await releaseHold(read);
      expect(content()).toBe("agent\n");
      expect(dirty()).toBe(false);
    });

    it("keeps a workspace's undone text while its save is out", async () => {
      state.checkEtags = true;
      const home = workspace.path;
      await openA("one\n");
      const { release, saved } = await saveHeld("two\n");
      await act(async () => latest?.setTabContent("a.ts", "one\n"));
      for (let index = 0; index < IDE_WORKSPACES_FULL + 1; index += 1) {
        await switchWorkspace(`${home}-other-${index}`);
      }
      await releaseHold(release);
      expect(await saved).toBe(true);
      await switchWorkspace(home);
      expect(content()).toBe("one\n");
      expect(dirty(), "the disk holds two").toBe(true);
      await act(async () => {
        await latest?.saveTab("a.ts");
      });
      expect(state.files["a.ts"]).toBe("one\n");
      expect(latest?.state.conflict).toBeNull();
    });

    it("lands in the IDE that was opened again meanwhile", async () => {
      state.checkEtags = true;
      await openA("one\n");
      const { release, saved } = await saveHeld("two\n");
      for (const root of roots) act(() => root.unmount());
      roots = [];
      await mount();
      expect(dirty()).toBe(true);
      await act(async () => latest?.setTabContent("a.ts", "three\n"));
      let second: Promise<boolean> | undefined;
      await act(async () => {
        second = latest?.saveTab("a.ts");
      });
      expect(writes(), "waits for the save the other view sent").toHaveLength(1);
      await releaseHold(release);
      expect(await saved).toBe(true);
      expect(await second).toBe(true);
      expect(writes().at(-1)).toEqual(["three\n", "etag of two\n"]);
      expect(latest?.state.conflict).toBeNull();
      expect(dirty()).toBe(false);
    });

    it.each([
      ["fails", true],
      ["lands", false],
    ])("is remembered as it ended when it %s after the IDE was left", async (_how, fails) => {
      await openA("one\n");
      if (fails) failNext("fs_write");
      const { release, saved } = await saveHeld("two\n");
      for (const root of roots) act(() => root.unmount());
      roots = [];
      await releaseHold(release);
      await saved;
      await mount();
      expect(content()).toBe("two\n");
      expect(dirty()).toBe(fails);
    });
  });

  describe("a file read for its tab", () => {
    const content = () => tab("a.ts")?.content;

    /** Has "mine" typed over "one" in a file an agent changed, and says so. */
    async function changedUnderEdits(): Promise<void> {
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "mine\n"));
      state.files["a.ts"] = "agent\n";
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      expect(latest?.state.external["a.ts"]).toBe("modified");
    }

    /** Presses Reload; its read waits for the returned release. */
    async function reloadHeld(): Promise<{ release: () => void; end: Promise<unknown> }> {
      const release = holdNext("fs_read");
      let end: Promise<unknown> = Promise.resolve();
      await act(async () => {
        end = (latest?.reload("a.ts") ?? end).catch((error: unknown) => error);
      });
      return { release, end };
    }

    it("replaces only the text Reload was asked to drop", async () => {
      await changedUnderEdits();
      const { release, end } = await reloadHeld();
      await act(async () => latest?.setTabContent("a.ts", "mine, and more\n"));
      await releaseHold(release);
      expect(await end).toBe("kept");
      expect(content()).toBe("mine, and more\n");
      expect(latest?.state.external["a.ts"]).toBe("modified");

      const again = await reloadHeld();
      await releaseHold(again.release);
      expect(await again.end).toBe("reloaded");
      expect(content()).toBe("agent\n");
      expect(latest?.state.external).toEqual({});
    });

    it("keeps the text when Reload cannot read the file", async () => {
      await changedUnderEdits();
      failNext("fs_read");
      await act(async () => {
        await expect(latest?.reload("a.ts")).rejects.toThrow("offline");
      });
      expect(tab("a.ts")).toMatchObject({ content: "mine\n", error: null });
      expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
    });

    it("does not show an older text because its answer came late", async () => {
      state.checkEtags = true;
      state.readsWhenSent = true;
      await openA("one\n");
      const slow = holdNext("fs_read");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      // A save begins and ends, and its own reread too, before the answer.
      await act(async () => latest?.setTabContent("a.ts", "two\n"));
      await act(async () => {
        expect(await latest?.saveTab("a.ts")).toBe(true);
      });
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await flush();
      const revision = tab("a.ts")?.diskRevision;
      await releaseHold(slow);
      expect(content()).toBe("two\n");
      expect(tab("a.ts")?.diskRevision, "its undo history stays").toBe(revision);
    });

    it("does not go back to an older read that a later one overtook", async () => {
      state.readsWhenSent = true;
      await openA("one\n");
      const slow = holdNext("fs_read");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      state.files["a.ts"] = "agent\n";
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await flush();
      expect(content()).toBe("agent\n");
      await releaseHold(slow);
      expect(content()).toBe("agent\n");
    });

    it("does not open by itself over a file opened and typed in meanwhile", async () => {
      state.files["a.ts"] = "one\n";
      const slow = holdNext("fs_read");
      await mount();
      await act(async () => latest?.openFile("a.ts"));
      await waitFor(() => tab("a.ts")?.loading === false);
      await act(async () => latest?.setTabContent("a.ts", "typed\n"));
      await releaseHold(slow);
      expect(content()).toBe("typed\n");
    });

    it("goes to the workspace on screen while another one is being shown", async () => {
      const home = workspace.path;
      await openA("home\n");
      await switchWorkspace(`${home}-away`);
      await waitFor(() => tab("a.ts")?.loading === false);
      await switchWorkspace(home);
      state.requests = [];
      let saved: Promise<boolean> | undefined;
      beforeRedraw = () => {
        beforeRedraw = null;
        latest?.setTabContent("a.ts", "typed at home\n");
        saved = latest?.saveTab("a.ts");
      };
      await switchWorkspace(`${home}-away`);
      expect(await saved).toBe(false);
      expect(state.requests.some((request) => request.type === "fs_write")).toBe(false);
      expect(content()).toBe("home\n");
      await switchWorkspace(home);
      expect(content()).toBe("typed at home\n");
    });
  });

  describe("an open conflict", () => {
    async function ask(): Promise<void> {
      state.checkEtags = true;
      await openA("one\n");
      state.files["a.ts"] = "theirs\n";
      await act(async () => latest?.setTabContent("a.ts", "mine\n"));
      await act(async () => {
        expect(await latest?.saveTab("a.ts")).toBe(false);
      });
      expect(latest?.state.conflict).toMatchObject({ mine: "mine\n", theirs: "theirs\n" });
    }

    it("takes theirs only while the file is what it shows", async () => {
      await ask();
      state.files["a.ts"] = "theirs again\n";
      await act(async () => latest?.resolveConflictTakeTheirs());
      expect(tab("a.ts")?.content).toBe("mine\n");
      expect(latest?.state.conflict).toMatchObject({ mine: "mine\n", theirs: "theirs again\n" });
      await act(async () => latest?.resolveConflictTakeTheirs());
      expect(tab("a.ts")).toMatchObject({
        content: "theirs again\n",
        etag: "etag of theirs again\n",
      });
      expect(latest?.state.conflict).toBeNull();
    });

    it("shows what was typed since, which Take theirs does not drop unseen", async () => {
      await ask();
      const release = holdNext("fs_read");
      await act(async () => {
        void latest?.resolveConflictTakeTheirs();
      });
      await act(async () => latest?.setTabContent("a.ts", "mine, and more\n"));
      await releaseHold(release);
      expect(tab("a.ts")?.content).toBe("mine, and more\n");
      expect(latest?.state.conflict).toMatchObject({ mine: "mine, and more\n" });
      await act(async () => latest?.resolveConflictKeepMine());
      expect(state.files["a.ts"]).toBe("mine, and more\n");
      expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
    });

    it("stays when the file cannot be read, and no reread answers it", async () => {
      await ask();
      failNext("fs_read");
      await act(async () => {
        await expect(latest?.resolveConflictTakeTheirs()).rejects.toThrow("offline");
      });
      // Undone to the text from before, the tab is clean, but still asked about.
      await act(async () => latest?.setTabContent("a.ts", "one\n"));
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await flush();
      expect(tab("a.ts")?.content).toBe("one\n");
      expect(latest?.state.conflict).toMatchObject({ mine: "one\n", theirs: "theirs\n" });
    });
  });

  describe("Revert file", () => {
    const shown = (path: string, over: Partial<FsDiff> = {}): FsDiff => ({
      ...diff(path),
      ...over,
    });
    const revert = async (of: FsDiff) => {
      let end: string | undefined;
      await act(async () => {
        end = await latest?.revertTo(of);
      });
      return end;
    };

    it("reverts a file that has no tab", async () => {
      await openA("one\n");
      expect(tab("b.ts")).toBeUndefined();
      expect(await revert(shown("b.ts"))).toBe("reverted");
      expect(state.files["b.ts"]).toBe("before\n");
      expect(tab("b.ts")).toBeUndefined();
    });

    it("writes nothing on another computer that came to the front meanwhile", async () => {
      let front = "machine:a";
      setKeptHosts({
        ofThread: () => front,
        ofComputer: () => front,
        ofClient: () => null,
        front: () => front,
        countOf: () => 1,
        hasThread: () => true,
        mayTake: () => true,
        remember: () => undefined,
      });
      workspace.owner = folderOwner();
      try {
        await openA("one\n");
        const release = holdNext("fs_read");
        let end: Promise<string> | undefined;
        await act(async () => {
          end = latest?.revertTo(shown("a.ts", { after: "one\n" }));
          end?.catch(() => undefined);
        });
        // It has the same file, with the same text.
        front = "machine:b";
        await releaseHold(release);
        await expect(end).rejects.toThrow();
        expect(state.requests.some((request) => request.type === "fs_write")).toBe(false);
        expect(state.files["a.ts"]).toBe("one\n");
      } finally {
        delete workspace.owner;
        resetKeptHostsForTests();
      }
    });

    it("gives an open tab the earlier text", async () => {
      await openA("one\n");
      expect(await revert(shown("a.ts", { after: "one\n" }))).toBe("reverted");
      expect(tab("a.ts")).toMatchObject({ content: "before\n", savedContent: "before\n" });
      expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
    });

    it("leaves a file alone that changed since the diff was read", async () => {
      state.files["b.ts"] = "newer\n";
      await openA("one\n");
      expect(await revert(shown("b.ts"))).toBe("changed");
      // And one that changes between the look and the write.
      state.files["b.ts"] = "b.ts\n";
      state.conflicts = ["newest\n"];
      expect(await revert(shown("b.ts"))).toBe("changed");
      expect(state.files["b.ts"]).toBe("newest\n");
      expect(latest?.state.conflict).toBeNull();
    });

    it("never takes unsaved edits with it", async () => {
      await openA("one\n");
      await act(async () => latest?.setTabContent("a.ts", "mine\n"));
      expect(await revert(shown("a.ts", { after: "one\n" }))).toBe("unsaved");
      expect(state.requests.some((request) => request.type === "fs_write")).toBe(false);
      await act(async () => latest?.setTabContent("a.ts", "one\n"));
      const release = holdNext("fs_write");
      let end: Promise<string> | undefined;
      await act(async () => {
        end = latest?.revertTo(shown("a.ts", { after: "one\n" }));
      });
      await act(async () => latest?.setTabContent("a.ts", "typed meanwhile\n"));
      await releaseHold(release);
      expect(await end).toBe("reverted");
      // The typed text is an edit of the file from before, and says so.
      expect(tab("a.ts")).toMatchObject({ content: "typed meanwhile\n", savedContent: "one\n" });
      expect(latest?.state.external["a.ts"]).toBe("modified");
    });

    const written = () =>
      state.requests
        .filter((request) => request.type === "fs_write")
        .map((request) => [request.content, request.base_etag]);

    /** Starts a revert of a.ts from "one", and leaves its next `type` waiting. */
    async function revertHeld(type: string): Promise<{
      release: () => void;
      end: Promise<unknown>;
    }> {
      const release = holdNext(type);
      let end: Promise<unknown> = Promise.resolve();
      await act(async () => {
        end = (latest?.revertTo(shown("a.ts", { after: "one\n" })) ?? end).catch(
          (error: unknown) => error,
        );
      });
      return { release, end };
    }

    it.each([
      ["is on its way", true],
      ["has landed", false],
    ])("never undoes a newer save that %s", async (_how, held) => {
      state.checkEtags = true;
      state.readsWhenSent = true;
      await openA("one\n");
      const { release, end } = await revertHeld("fs_read");
      await act(async () => latest?.setTabContent("a.ts", "newer\n"));
      const write = held ? holdNext("fs_write") : null;
      let saved: Promise<boolean> | undefined;
      await act(async () => {
        saved = latest?.saveTab("a.ts");
      });
      await flush();
      await releaseHold(release);
      if (write) await releaseHold(write);
      expect(await saved).toBe(true);
      expect(await end).toBe("changed");
      expect(written()).toEqual([["newer\n", "etag of one\n"]]);
      expect(state.files["a.ts"]).toBe("newer\n");
      expect(tab("a.ts")?.content).toBe("newer\n");
    });

    it("stops when something was typed while it looked at the file", async () => {
      await openA("one\n");
      const { release, end } = await revertHeld("fs_read");
      await act(async () => latest?.setTabContent("a.ts", "typed\n"));
      await releaseHold(release);
      expect(await end).toBe("unsaved");
      expect(written()).toEqual([]);
      expect(tab("a.ts")?.content).toBe("typed\n");
    });

    it("asks before a save that was made while it was written replaces it", async () => {
      state.checkEtags = true;
      await openA("one\n");
      const { release, end } = await revertHeld("fs_write");
      await act(async () => latest?.setTabContent("a.ts", "typed\n"));
      let saved: Promise<boolean> | undefined;
      await act(async () => {
        saved = latest?.saveTab("a.ts");
      });
      await releaseHold(release);
      expect(await end).toBe("reverted");
      expect(await saved).toBe(false);
      expect(state.files["a.ts"]).toBe("before\n");
      expect(latest?.state.conflict).toMatchObject({ mine: "typed\n", theirs: "before\n" });
    });

    it("leaves nothing to ask when Save was pressed on the text it replaced", async () => {
      state.checkEtags = true;
      await openA("one\n");
      const { release, end } = await revertHeld("fs_write");
      await act(async () => {
        void latest?.saveTab("a.ts");
      });
      await releaseHold(release);
      expect(await end).toBe("reverted");
      expect(state.files["a.ts"]).toBe("before\n");
      expect(latest?.state.conflict).toBeNull();
      expect(tab("a.ts")?.content).toBe("before\n");
    });

    it("is not taken for an edit of the tab's own when its answer was lost", async () => {
      state.checkEtags = true;
      await openA("one\n");
      state.loseAnswer = true;
      const { release, end } = await revertHeld("fs_write");
      await releaseHold(release);
      expect(await end).toBeInstanceOf(Error);
      expect(isDirtyTab(tab("a.ts") ?? null), "the disk is not known").toBe(true);
      await act(async () => {
        expect(await latest?.saveTab("a.ts")).toBe(false);
      });
      expect(state.files["a.ts"]).toBe("before\n");
      expect(latest?.state.conflict).toMatchObject({ mine: "one\n", theirs: "before\n" });
    });
  });

  describe("the open diff", () => {
    const diffs = () => state.requests.filter((request) => request.type === "fs_diff");

    async function openDiffOfA(source: "head" | "branch" | "commit" = "head"): Promise<void> {
      await openA("one\n");
      await act(async () => {
        if (source === "head") await latest?.openDiff("a.ts", "head");
        else await latest?.selectDiffSource(source);
      });
      await waitFor(() => latest?.state.diff !== null);
      state.requests = [];
      vi.useFakeTimers();
    }

    async function settle(): Promise<void> {
      await act(async () => vi.advanceTimersByTime(DIFF_REFRESH_MS));
      await flush();
    }

    afterEach(() => {
      vi.useRealTimers();
    });

    it("is read again once, in place, after its file changed", async () => {
      await openDiffOfA();
      const shown = latest?.state.diff;
      await act(async () => emit(batch([{ path: "b.ts", change: "modified" }], false)));
      await settle();
      expect(diffs()).toHaveLength(0);

      const release = holdNext("fs_diff");
      await act(async () => {
        emit(batch([{ path: "a.ts", change: "modified" }], false));
        emit(batch([{ path: "a.ts", change: "modified" }], false));
      });
      await settle();
      expect(diffs()).toHaveLength(1);
      expect(latest?.state.diffLoading).toBe(false);
      expect(latest?.state.diff).toBe(shown);
      await releaseHold(release);
      expect(latest?.state.diff).not.toBe(shown);
      expect(latest?.state.diff?.path).toBe("a.ts");
    });

    it("drops the reread when another file was picked meanwhile", async () => {
      await openDiffOfA();
      const release = holdNext("fs_diff");
      await act(async () => emit(batch([], true)));
      await settle();
      await act(async () => {
        await latest?.openDiff("b.ts", "head");
      });
      await releaseHold(release);
      expect(latest?.state.diff?.path).toBe("b.ts");
    });

    it("refreshes a Branch list with its file", async () => {
      await openDiffOfA("branch");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await settle();
      expect(diffs()).toHaveLength(1);
      expect(state.requests.filter((request) => request.type === "fs_diff_files")).toHaveLength(1);
      expect(latest?.state.filesLoading).toBe(false);
    });

    it("leaves a commit's diff alone", async () => {
      await openDiffOfA("commit");
      await act(async () => emit(batch([{ path: "a.ts", change: "modified" }], false)));
      await settle();
      expect(diffs()).toHaveLength(0);
    });

    it("is read again when the thread settles, since a commit changes no file", async () => {
      await openDiffOfA();
      workspace.activity = "2026-12-25T10:00:00Z";
      await act(async () => setEpoch?.((value) => value + 1));
      await act(async () => vi.advanceTimersByTime(1_000));
      await flush();
      expect(diffs()).toHaveLength(1);
    });
  });

  it("a new search cancels the one still running, and so does leaving", async () => {
    await mount();
    const search = (query: string) =>
      act(async () => {
        await latest?.runSearch({ query, regex: false, caseSensitive: false, glob: null });
      });
    await search("first");
    await search("second");
    const cancels = () =>
      state.requests
        .filter((request) => request.type === "fs_search_cancel")
        .map((request) => request.search_id);
    expect(cancels()).toEqual(["search-1"]);

    await switchWorkspace("/elsewhere");
    expect(cancels()).toEqual(["search-1", "search-2"]);
  });

  it("a lost session ends the search without cancelling the next session’s id", async () => {
    await mount();
    await act(async () => {
      await latest?.runSearch({ query: "foo", regex: false, caseSensitive: false, glob: null });
    });
    act(() => {
      for (const end of [...state.ends]) end();
    });
    expect(latest?.state.search.running).toBe(false);
    expect(latest?.state.search.searchId).toBeNull();
    expect(latest?.state.search.error).not.toBeNull();
    expect(state.ends.size).toBe(0);
    expect(state.requests.some((request) => request.type === "fs_search_cancel")).toBe(false);
  });

  it("clearing the query and searching again leaves no spinner", async () => {
    await mount();
    const run = (query: string) =>
      act(async () => {
        await latest?.runSearch({ query, regex: false, caseSensitive: false, glob: null });
      });
    await run("foo");
    expect(latest?.state.search.running).toBe(true);
    // Esc clears the query, then Enter runs the empty search.
    await run("");
    expect(latest?.state.search.running).toBe(false);
    expect(latest?.state.search.searchId).toBeNull();
    expect(latest?.state.search.results).toEqual([]);
  });

  describe("a search that is refined", () => {
    const match = (path: string) => ({ path, line_number: 1, column: 1, preview: path });
    const run = (query: string) =>
      act(async () => {
        await latest?.runSearch({ query, regex: false, caseSensitive: false, glob: null });
      });
    const batch = (search_id: string, paths: string[], done: boolean) =>
      act(async () => {
        const results = paths.map(match);
        const event = { type: "fs_search_batch", search_id, results, done, truncated: false };
        for (const listener of [...state.listeners]) listener({ event });
      });
    const shown = () => {
      const search = latest?.state.search;
      return { paths: search?.results.map((each) => each.path), stale: search?.stale };
    };
    const held = { paths: ["old.ts"], stale: true };

    beforeEach(async () => {
      await mount();
      await run("foo");
      await batch("search-1", ["old.ts"], true);
      expect(shown()).toEqual({ paths: ["old.ts"], stale: false });
    });

    it("keeps the last matches until its own arrive, and never mixes them", async () => {
      await run("foobar");
      expect(shown()).toEqual(held);
      await batch("search-1", ["late.ts"], false);
      await batch("search-2", [], false);
      expect(shown()).toEqual(held);
      await batch("search-2", ["new.ts"], false);
      expect(shown()).toEqual({ paths: ["new.ts"], stale: false });
      await batch("search-2", ["more.ts"], true);
      expect(shown()).toEqual({ paths: ["new.ts", "more.ts"], stale: false });
    });

    it.each([
      ["finds nothing", () => batch("search-2", [], true)],
      ["is stopped", () => act(async () => latest?.stopSearch())],
      [
        "loses its connection",
        async () =>
          act(() => {
            for (const end of [...state.ends]) end();
          }),
      ],
    ])("lets them go when it %s", async (_how, end) => {
      await run("foobar");
      expect(shown()).toEqual(held);
      await end();
      expect(shown()).toEqual({ paths: [], stale: false });
      expect(latest?.state.search.running).toBe(false);
    });

    it("lets them go when it is refused", async () => {
      state.fail = { type: "fs_search", error: new Error("bad pattern") };
      await run("foo(");
      expect(shown()).toEqual({ paths: [], stale: false });
      expect(latest?.state.search.error).not.toBeNull();
    });
  });

  it("coming back to a workspace left mid-search shows no stuck spinner", async () => {
    const home = workspace.path;
    await mount();
    await act(async () => {
      await latest?.runSearch({ query: "foo", regex: false, caseSensitive: false, glob: null });
    });
    expect(latest?.state.search.running).toBe(true);
    await switchWorkspace(`${home}-away`);
    await switchWorkspace(home);
    expect(latest?.state.workspaceKey).toBe(`host_1\u0000${home}`);
    expect(latest?.state.search.query).toBe("foo");
    expect(latest?.state.search.running).toBe(false);
    expect(latest?.state.search.searchId).toBeNull();
  });

  it("cancels a replaced search when its late start arrives, and keeps the newer one", async () => {
    await mount();
    let release!: () => void;
    state.holds.push({
      type: "fs_search",
      promise: new Promise<void>((resolve) => {
        release = resolve;
      }),
    });
    const run = (query: string) =>
      latest?.runSearch({ query, regex: false, caseSensitive: false, glob: null });
    let first: Promise<void> | undefined;
    await act(async () => {
      first = run("first");
    });
    await act(async () => {
      await run("second");
    });
    expect(latest?.state.search.searchId).toBe("search-2");
    await act(async () => {
      release();
      await first;
    });
    const cancels = state.requests
      .filter((request) => request.type === "fs_search_cancel")
      .map((request) => request.search_id);
    expect(cancels).toEqual(["search-1"]);
    expect(latest?.state.search.searchId).toBe("search-2");
    expect(latest?.state.search.running).toBe(true);
  });

  it("stopping a search cancels it, or its start when that arrives, and stops running", async () => {
    await mount();
    const run = (query: string) =>
      latest?.runSearch({ query, regex: false, caseSensitive: false, glob: null });
    const cancels = () =>
      state.requests
        .filter((request) => request.type === "fs_search_cancel")
        .map((request) => request.search_id);
    await act(async () => {
      await run("first");
    });
    await act(async () => latest?.stopSearch());
    expect(cancels()).toEqual(["search-1"]);
    expect(latest?.state.search.running).toBe(false);

    let release!: () => void;
    state.holds.push({
      type: "fs_search",
      promise: new Promise<void>((resolve) => {
        release = resolve;
      }),
    });
    let second: Promise<void> | undefined;
    await act(async () => {
      second = run("second");
    });
    await act(async () => latest?.stopSearch());
    expect(latest?.state.search.running).toBe(false);
    await act(async () => {
      release();
      await second;
    });
    expect(cancels()).toEqual(["search-1", "search-2"]);
    expect(latest?.state.search.running).toBe(false);
  });
});

describe("unsaved edits are kept on this device (ADR-309)", () => {
  const tab = (path: string) => latest?.state.tabs.tabs.find((entry) => entry.path === path);
  const writes = () => state.requests.filter((request) => request.type === "fs_write");
  let idb: FakeIndexedDb;
  const rows = () =>
    [...(idb.rows("rein-kept-work", "work")?.keys() ?? [])].map((key) => String(key));

  /** What was asked of the database has been answered, and drawn. */
  const settled = () =>
    act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 40));
    });

  /** Opens a file and types in it. */
  async function edit(path: string, disk: string, mine: string): Promise<void> {
    state.files[path] = disk;
    if (!latest) await mount();
    await act(async () => latest?.openFile(path));
    await waitFor(() => tab(path)?.loading === false);
    await act(async () => latest?.setTabContent(path, mine));
  }

  /** The connections' hellos after a page is opened. */
  let hello: () => void;

  /** The page goes, with everything in its memory, and the IDE is opened again. */
  async function reload(): Promise<void> {
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    for (const root of roots) act(() => root.unmount());
    roots = [];
    ideCacheForTests().clear();
    await resetKeptWorkForTests();
    hello();
    state.requests = [];
    latest = null;
    await mount();
    await settled();
  }

  /** Whether the browser would ask before the page is left. */
  function asks(): boolean {
    const event = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  }

  beforeEach(async () => {
    ideCacheForTests().clear();
    // What the last case left waiting never reaches this one's database.
    await resetKeptWorkForTests();
    localStorage.clear();
    idb = fakeIndexedDb();
    vi.stubGlobal("indexedDB", idb.factory);
    workspace.computer = null;
    state.checkEtags = true;
    hello = () => void reachDaemon("journal:a");
    hello();
  });

  afterEach(() => {
    endRefusals(() => true);
    delete workspace.branch;
    delete workspace.computer;
    vi.unstubAllGlobals();
  });

  it("brings an edit back after a reload, and saves it over the file it was made on", async () => {
    await edit("a.ts", "one\n", "mine\n");
    await edit("b.ts", "two\n", "mine too\n");
    await reload();
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(tab("b.ts")?.content).toBe("mine too\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
    await waitFor(() => tab("a.ts")?.unsettled === false);
    expect(latest?.state.external).toEqual({});
    expect(writes()).toEqual([]);

    await act(async () => expect(await latest?.saveTab("a.ts")).toBe(true));
    expect(state.files["a.ts"]).toBe("mine\n");
    await reload();
    // The IDE opens a first file by itself, which is this one: as it is on disk.
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
    expect(tab("b.ts")?.content).toBe("mine too\n");
    expect(rows()).toEqual([expect.stringContaining("b.ts")]);
  });

  it("does not take opening the IDE for a change of what it brings back", async () => {
    const index = () => [...(idb.rows("rein-kept-work", "workIndex")?.values() ?? [])];
    const kept = () => index().filter((row) => "kind" in row);
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    const [before] = kept();
    expect(before).toMatchObject({ kind: "ide-edit" });
    for (let opened = 0; opened < 2; opened += 1) {
      await reload();
      expect(tab("a.ts")?.content).toBe("mine\n");
    }
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    // The same row, so its 30 days run from the last change.
    expect(kept()).toEqual([before]);
  });

  it("never writes over a file that changed since: it says so, and a save asks", async () => {
    await edit("a.ts", "one\n", "mine\n");
    state.files["a.ts"] = "agent\n";
    await reload();
    await waitFor(() => latest?.state.external["a.ts"] === "modified");
    expect(tab("a.ts")?.content).toBe("mine\n");
    await act(async () => expect(await latest?.saveTab("a.ts")).toBe(false));
    expect(latest?.state.conflict).toMatchObject({ mine: "mine\n", theirs: "agent\n" });
    expect(state.files["a.ts"]).toBe("agent\n");
  });

  it("knows its own text on disk, saved just before the page went", async () => {
    await edit("a.ts", "one\n", "mine\n");
    state.files["a.ts"] = "mine\n";
    await reload();
    await waitFor(() => tab("a.ts")?.unsettled === false);
    expect(latest?.state.external).toEqual({});
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(false);
    await settled();
    expect(rows()).toEqual([]);
  });

  it("does not take a file that is not text any more for an emptied one", async () => {
    await edit("a.ts", "one\n", "");
    state.files["a.ts"] = "PNG";
    state.binary.add("a.ts");
    await reload();
    await waitFor(() => latest?.state.external["a.ts"] === "modified");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
    await act(async () => expect(await latest?.saveTab("a.ts")).toBe(false));
    expect(state.files["a.ts"]).toBe("PNG");
  });

  it("does not bring back an edit that was given up", async () => {
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    expect(rows()).toHaveLength(1);
    await act(async () => latest?.confirmClose("a.ts"));
    await settled();
    expect(rows()).toEqual([]);
  });

  it("brings edits back once a late connection says whose they are", async () => {
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    hello = () => undefined;
    await reload();
    await waitFor(() => tab("a.ts")?.loading === false);
    expect(tab("a.ts")?.content).toBe("one\n");
    act(() => void reachDaemon("journal:a"));
    await settled();
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
  });

  it("keeps them apart from the same path on another computer", async () => {
    hello = () => {
      reachDaemon("journal:a", "machine:m_1");
      reachDaemon("journal:b", "machine:m_2");
    };
    hello();
    workspace.computer = "machine:m_1";
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    workspace.computer = "machine:m_2";
    await reload();
    await waitFor(() => tab("a.ts")?.loading === false);
    expect(tab("a.ts")?.content).toBe("one\n");
    expect(rows()).toHaveLength(1);
  });

  it("shows no edit of the computer whose pairing another one took over", async () => {
    let paired = "paired:a";
    setKeptHosts({
      ofThread: () => paired,
      ofComputer: () => paired,
      ofClient: () => null,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    try {
      workspace.owner = folderOwner();
      // It cannot be stored, so it is only in the page.
      await edit(".env", "KEY=a\n", "KEY=of the first\n");
      paired = "paired:b";
      workspace.owner = folderOwner();
      for (const root of roots) act(() => root.unmount());
      roots = [];
      latest = null;
      await mount();
      await settled();
      expect(tab(".env")).toBeUndefined();
    } finally {
      delete workspace.owner;
      resetKeptHostsForTests();
    }
  });

  it("treats an edit whose original was dropped as a conflict, on any file", async () => {
    await edit("a.ts", "one\n", "mine\n");
    await edit("b.ts", "two\n", "\n");
    await act(async () => latest?.setTabContent("b.ts", ""));
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    act(() => noteRefusal("local", { name: "", host: null }, Date.now() - REFUSED_KEEP_MS));
    await act(async () => forgetLongRefused());
    await settled();
    // Neither shown nor in memory while it refuses.
    expect(ideCacheForTests().holdsEdits()).toBe(false);
    act(() => noteAccepted("local"));
    await reload();
    await waitFor(() => latest?.state.external["a.ts"] === "modified");
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(tab("b.ts")?.content).toBe("");
    expect(isDirtyTab(tab("b.ts") ?? null)).toBe(true);
    await act(async () => expect(await latest?.saveTab("a.ts")).toBe(false));
    expect(latest?.state.conflict).toMatchObject({ mine: "mine\n", theirs: "one\n" });
    expect(state.files["a.ts"]).toBe("one\n");
  });

  it("closes an edit the person threw away while its computer refused", async () => {
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    act(() => noteRefusal("local", { name: "", host: null }));
    const { result } = renderHook(() => useUnsentWork("local"));
    await settled();
    expect(result.current.unsent).toMatchObject([{ about: "a.ts", text: "mine\n" }]);
    const [offered] = result.current.unsent;
    if (!offered) throw new Error("nothing is offered");
    act(() => result.current.discard(offered));
    await settled();
    expect(rows()).toEqual([]);
    expect(tab("a.ts")).toBeUndefined();
  });

  it("removes a stored edit the moment a diff says its file was an environment file", async () => {
    await edit("notes.txt", "KEY=a\n", "KEY=b\n");
    await edit("b.ts", "two\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    expect(rows()).toHaveLength(2);
    state.oldPaths = { "notes.txt": ".env" };
    await act(async () => latest?.openDiff("notes.txt", "head"));
    await settled();
    expect(rows()).toEqual([expect.stringContaining("b.ts")]);
    expect(tab("notes.txt")?.content).toBe("KEY=b\n");
    expect(asks()).toBe(true);
    // Nor is it written again.
    await act(async () => latest?.setTabContent("notes.txt", "KEY=c\n"));
    asks();
    await settled();
    expect(rows()).toHaveLength(1);
  });

  it("knows the branch an edit was begun on, and says so on another one", async () => {
    const key = () => latest?.state.workspaceKey ?? null;
    workspace.branch = "main";
    await edit("a.ts", "one\n", "mine\n");
    expect(otherBranchOf(key(), "a.ts", workspace.branch)).toBeNull();
    workspace.branch = "feature";
    await reload();
    expect(tab("a.ts")?.content).toBe("mine\n");
    expect(otherBranchOf(key(), "a.ts", workspace.branch)).toBe("main");
    expect([...(idb.rows("rein-kept-work", "work")?.values() ?? [])]).toMatchObject([
      { more: { branch: "main" } },
    ]);
    // Typing on does not make it an edit of this branch, and saving ends it.
    await act(async () => latest?.setTabContent("a.ts", "mine too\n"));
    await reload();
    expect(otherBranchOf(key(), "a.ts", workspace.branch)).toBe("main");
    await act(async () => expect(await latest?.saveTab("a.ts")).toBe(true));
    expect(otherBranchOf(key(), "a.ts", workspace.branch)).toBeNull();
  });

  it("forgets them at sign-out, and writes none of them back", async () => {
    workspace.computer = "machine:m_1";
    reachDaemon("journal:a", "machine:m_1");
    await edit("a.ts", "one\n", "mine\n");
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    expect(rows()).toHaveLength(1);
    await act(async () => forgetSavedThreads());
    await settled();
    expect(rows()).toEqual([]);
    window.dispatchEvent(new Event("pagehide"));
    await settled();
    expect(rows()).toEqual([]);
    expect(tab("a.ts")).toBeUndefined();
  });

  it("keeps an edit of this device's own computer open at sign-out, and stores it again", async () => {
    setKeptHosts({
      ofThread: () => "paired:a",
      ofComputer: () => "paired:a",
      ofClient: () => null,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    try {
      workspace.owner = folderOwner();
      await edit("a.ts", "one\n", "mine\n");
      window.dispatchEvent(new Event("pagehide"));
      await settled();
      expect(rows()).toHaveLength(1);
      await act(async () => forgetSavedThreads());
      await settled();
      expect(rows()).toEqual([]);
      // The view asks anew whose the folder is.
      workspace.owner = folderOwner();
      for (const root of roots) act(() => root.unmount());
      roots = [];
      latest = null;
      await mount();
      await settled();
      expect(tab("a.ts")?.content).toBe("mine\n");
      expect(isDirtyTab(tab("a.ts") ?? null)).toBe(true);
      // The connection's next hello.
      act(() => hello());
      await settled();
      window.dispatchEvent(new Event("pagehide"));
      await settled();
      expect(rows()).toHaveLength(1);
    } finally {
      delete workspace.owner;
      resetKeptHostsForTests();
    }
  });

  it("stores an edit of another folder again after a sign-out, which nobody opened since", async () => {
    const first = workspace.path;
    try {
      await edit("a.ts", "one\n", "mine\n");
      for (const root of roots) act(() => root.unmount());
      roots = [];
      latest = null;
      workspace.path = "/other";
      await mount();
      await settled();
      await act(async () => forgetSavedThreads());
      await settled();
      expect(rows()).toEqual([]);
      act(() => hello());
      window.dispatchEvent(new Event("pagehide"));
      await settled();
      expect(rows()).toEqual([expect.stringContaining(`"${first}","a.ts"`)]);
    } finally {
      workspace.path = first;
    }
  });

  it("names the folders of an older daemon the same after each of its hellos", () => {
    let owner = "once:first";
    setKeptHosts({
      ofThread: () => owner,
      ofComputer: () => owner,
      ofClient: () => null,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    try {
      const before = folderOwner();
      owner = "once:second";
      expect(folderOwner()).toBe(before);
      owner = "journal:a";
      expect(folderOwner()).not.toBe(before);
    } finally {
      resetKeptHostsForTests();
    }
  });

  it("asks before the page is left only when an edit cannot be kept", async () => {
    await edit("a.ts", "one\n", "one\n");
    expect(asks()).toBe(false);
    await act(async () => latest?.setTabContent("a.ts", "mine\n"));
    // Not written yet; asking writes it.
    expect(asks()).toBe(true);
    await settled();
    expect(asks()).toBe(false);

    idb.failWrites("rein-kept-work", "work");
    await act(async () => latest?.setTabContent("a.ts", "mine, longer\n"));
    await settled();
    expect(asks()).toBe(true);
    await settled();
    expect(asks()).toBe(true);
    idb.allowWrites("rein-kept-work", "work");
    await settled();
    expect(asks()).toBe(false);

    await act(async () => latest?.confirmClose("a.ts"));
    await settled();
    // A file for secrets is never put in web storage.
    await edit(".env", "KEY=a\n", "KEY=b\n");
    asks();
    await settled();
    expect(asks()).toBe(true);
    expect(rows()).toEqual([]);
    // Nor is a key under another name.
    const key = `-----BEGIN ${"EC"} PRIVATE KEY-----`;
    await edit("notes.txt", `${key}\n`, `${key}\nmore\n`);
    asks();
    await settled();
    expect(rows()).toEqual([]);
    await act(async () => latest?.confirmClose("notes.txt"));
    await act(async () => expect(await latest?.saveTab(".env")).toBe(true));
    expect(asks()).toBe(false);
  });
});
