// @vitest-environment jsdom

import { renderHook, waitFor } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FileEntry, FsListing } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import {
  clearWorkspaceFilesCache,
  loadWorkspaceFiles,
  MAX_INDEXED_FILES,
  readWorkspaceFilesCache,
  useWorkspaceFiles,
  WORKSPACE_INDEXES_MAX,
  WorkspaceFilesContext,
  walkWorkspace,
  workspaceIndexCount,
} from "./workspaceFiles";

await ensureNamespaces(["composer"]);

function file(path: string): FileEntry {
  return {
    name: path.split("/").pop() ?? path,
    path,
    kind: "file",
    size_bytes: 10,
    modified_at: null,
    git_status: null,
  };
}

function directory(path: string): FileEntry {
  return {
    name: path.split("/").pop() ?? path,
    path,
    kind: "directory",
    size_bytes: 0,
    modified_at: null,
    git_status: null,
  };
}

function symlink(path: string): FileEntry {
  return {
    name: path.split("/").pop() ?? path,
    path,
    kind: "symlink",
    size_bytes: 0,
    modified_at: null,
    git_status: null,
  };
}

function listing(path: string, entries: FileEntry[]): FsListing {
  return { workspace: "/work/repo", path, entries, truncated: false };
}

const target = { host: "host_1", workspace: "/work/repo" };

beforeEach(() => {
  clearWorkspaceFilesCache();
});

describe("workspace file walk", () => {
  it("collects files and prunes ignored directories and symlinks", async () => {
    const tree: Record<string, FileEntry[]> = {
      "": [directory("src"), directory("node_modules"), file("README.md"), symlink("link")],
      src: [file("src/main.ts"), directory("src/nested")],
      node_modules: [file("node_modules/pkg/index.js")],
      "src/nested": [file("src/nested/deep.ts")],
    };
    const lister = vi.fn(async ({ path }: { path: string }) => listing(path, tree[path] ?? []));

    const index = await walkWorkspace(target, lister);

    expect(index.files).toEqual(["README.md", "src/main.ts", "src/nested/deep.ts"]);
    expect(index.truncated).toBe(false);
    expect(lister).not.toHaveBeenCalledWith(expect.objectContaining({ path: "node_modules" }));
  });

  it("keeps the files from directories that answered but marks the index incomplete", async () => {
    const lister = async ({ path }: { path: string }) => {
      if (path === "broken") throw new Error("permission denied");
      if (path === "") return listing("", [directory("broken"), directory("src")]);
      return listing(path, [file(`${path}/file.ts`)]);
    };

    await expect(walkWorkspace(target, lister)).resolves.toEqual({
      files: ["src/file.ts"],
      // A listing that failed is not an empty directory: the picker says the
      // index is a prefix instead of claiming nothing else exists.
      truncated: true,
    });
  });

  it("rejects when the root listing fails so the picker can show its error", async () => {
    const lister = async ({ path }: { path: string }) => {
      if (path === "") throw new Error("The workspace could not be read.");
      return listing(path, []);
    };

    await expect(walkWorkspace(target, lister)).rejects.toThrow("The workspace could not be read.");
  });

  it("stops at the file cap", async () => {
    const many = Array.from({ length: MAX_INDEXED_FILES + 25 }, (_, index) =>
      file(`src/file-${index}.ts`),
    );
    const lister = async ({ path }: { path: string }) =>
      listing(path, path === "" ? [directory("src")] : many);

    const index = await walkWorkspace(target, lister);
    expect(index.files).toHaveLength(MAX_INDEXED_FILES);
    expect(index.truncated).toBe(true);
  });

  it("calls exactly the file cap complete when nothing was dropped", async () => {
    const many = Array.from({ length: MAX_INDEXED_FILES }, (_, index) =>
      file(`src/file-${index}.ts`),
    );
    const lister = async ({ path }: { path: string }) =>
      listing(path, path === "" ? [directory("src")] : many);

    const index = await walkWorkspace(target, lister);

    expect(index.files).toHaveLength(MAX_INDEXED_FILES);
    // Every file the walk saw is in the index, so there is nothing to warn
    // about and no sparse result to explain.
    expect(index.truncated).toBe(false);
  });

  it("does not descend past the depth cap", async () => {
    const lister = async ({ path }: { path: string }) => {
      const depth = path.split("/").filter(Boolean).length;
      return listing(path, [
        ...(depth < 20 ? [directory(path ? `${path}/next` : "next")] : []),
        file(path ? `${path}/file.ts` : "file.ts"),
      ]);
    };

    const index = await walkWorkspace(target, lister);
    expect(index.files).toContain("next/next/next/next/next/next/next/next/file.ts");
    expect(index.files.some((path) => path.split("/").length > 10)).toBe(false);
    // Directories below the depth cap are left out, so the list is incomplete.
    expect(index.truncated).toBe(true);
  });

  it("never descends into an ignored folder at the depth cap", async () => {
    const lister = async ({ path }: { path: string }) => {
      const depth = path.split("/").filter(Boolean).length;
      if (depth < 8) {
        return listing(path, [directory(path ? `${path}/next` : "next")]);
      }
      // At the deepest level the only entry is one the walk ignores anyway.
      return listing(path, [directory(`${path}/node_modules`)]);
    };

    const index = await walkWorkspace(target, lister);

    // The ignored folder was not omitted from the index, because it was never
    // going to be in it; the walk is complete rather than truncated.
    expect(index).toEqual({ files: [], truncated: false });
  });

  it("reports a listing the daemon itself truncated", async () => {
    const lister = async ({ path }: { path: string }) => ({
      ...listing(path, path === "" ? [file("a.ts")] : []),
      truncated: true,
    });
    await expect(walkWorkspace(target, lister)).resolves.toEqual({
      files: ["a.ts"],
      truncated: true,
    });
  });

  it("reports the directory cap", async () => {
    const directories = Array.from({ length: 300 }, (_, index) => directory(`dir-${index}`));
    const lister = async ({ path }: { path: string }) =>
      listing(path, path === "" ? directories : []);
    const index = await walkWorkspace(target, lister);
    expect(index.truncated).toBe(true);
  });

  it("counts failed listings against the directory budget", async () => {
    const directories = Array.from({ length: 300 }, (_, index) => directory(`dir-${index}`));
    const lister = vi.fn(async ({ path }: { path: string }) => {
      if (path === "") return listing("", directories);
      throw new Error("permission denied");
    });

    const index = await walkWorkspace(target, lister);

    expect(index).toEqual({ files: [], truncated: true });
    // The root plus 249 children: failures spend the budget too, and no batch
    // may start more listings than the budget still allows.
    expect(lister).toHaveBeenCalledTimes(250);
  });

  it("never grows past the file cap across one batch", async () => {
    const siblings = Array.from({ length: 6 }, (_, index) => directory(`dir-${index}`));
    const lister = async ({ path }: { path: string }) => {
      if (path === "") return listing("", siblings);
      const files = Array.from({ length: 1_000 }, (_, index) => file(`${path}/file-${index}.ts`));
      return listing(path, files);
    };

    const index = await walkWorkspace(target, lister);

    // Six siblings of 1,000 files fit in one batch; the remaining siblings
    // add nothing once the cap is reached, and their files are what makes the
    // index a prefix.
    expect(index.files).toHaveLength(MAX_INDEXED_FILES);
    expect(index.truncated).toBe(true);
  });
});

describe("workspace file cache", () => {
  it("shares one walk between concurrent loads", async () => {
    const lister = vi.fn(async ({ path }: { path: string }) =>
      listing(path, path === "" ? [file("a.ts"), file("b.ts")] : []),
    );
    const [first, second] = await Promise.all([
      loadWorkspaceFiles(target, lister),
      loadWorkspaceFiles(target, lister),
    ]);
    expect(first).toEqual({ files: ["a.ts", "b.ts"], truncated: false });
    expect(second).toEqual({ files: ["a.ts", "b.ts"], truncated: false });
    expect(lister).toHaveBeenCalledTimes(1);
  });

  it("returns a completed index without walking again", async () => {
    const lister = vi.fn(async ({ path }: { path: string }) =>
      listing(path, path === "" ? [file("a.ts")] : []),
    );
    await loadWorkspaceFiles(target, lister);
    await loadWorkspaceFiles(target, lister);
    expect(lister).toHaveBeenCalledTimes(1);
    expect(readWorkspaceFilesCache(target)).toEqual({
      files: ["a.ts"],
      truncated: false,
    });
  });
});

describe("workspace file hook", () => {
  it("does not show the previous workspace's files after the target changes", async () => {
    const lister = async ({ workspace, path }: { workspace: string; path: string }) =>
      path === ""
        ? listing(
            path,
            workspace.endsWith("/one") ? [file("only-in-one.ts")] : [file("only-in-two.ts")],
          )
        : listing(path, []);
    const wrapper = ({ children }: { children: ReactNode }) =>
      createElement(WorkspaceFilesContext.Provider, { value: lister }, children);
    // Record every render's value: the bug is the render before the effect,
    // which `result.current` alone would no longer show.
    const renders: string[][] = [];
    const { result, rerender } = renderHook(
      ({ workspace }: { workspace: string }) => {
        const state = useWorkspaceFiles({ host: "host_1", workspace }, true);
        renders.push(state.files);
        return state;
      },
      { initialProps: { workspace: "/work/one" }, wrapper },
    );
    await waitFor(() => expect(result.current.files).toEqual(["only-in-one.ts"]));

    const firstNewRender = renders.length;
    rerender({ workspace: "/work/two" });

    // Before the new walk answers, the picker must not render the old
    // workspace's index as if it belonged to this one.
    expect(renders[firstNewRender]).toEqual([]);
    expect(result.current.files).toEqual([]);
    await waitFor(() => expect(result.current.files).toEqual(["only-in-two.ts"]));
  });

  it("reads as loading, not an empty workspace, on the first render for a new target", async () => {
    const lister = async ({ workspace, path }: { workspace: string; path: string }) =>
      path === ""
        ? listing(
            path,
            workspace.endsWith("/one") ? [file("only-in-one.ts")] : [file("only-in-two.ts")],
          )
        : listing(path, []);
    const wrapper = ({ children }: { children: ReactNode }) =>
      createElement(WorkspaceFilesContext.Provider, { value: lister }, children);
    const states: Array<{ files: string[]; loading: boolean; error: string | null }> = [];
    const { result, rerender } = renderHook(
      ({ workspace }: { workspace: string }) => {
        const state = useWorkspaceFiles({ host: "host_1", workspace }, true);
        states.push(state);
        return state;
      },
      { initialProps: { workspace: "/work/one" }, wrapper },
    );
    await waitFor(() => expect(result.current.files).toEqual(["only-in-one.ts"]));

    const firstNewRender = states.length;
    rerender({ workspace: "/work/two" });

    // The frame before the new walk answers has no files yet, but it is a
    // workspace being read, not an empty one: the picker must not say
    // "No files in …".
    expect(states[firstNewRender]).toMatchObject({ files: [], loading: true, error: null });
    await waitFor(() => expect(result.current.files).toEqual(["only-in-two.ts"]));
    expect(result.current.loading).toBe(false);
  });
});

describe("workspace indexes kept", () => {
  it("keeps the most recently indexed few, not every workspace ever opened", async () => {
    clearWorkspaceFilesCache();
    const lister = async ({ path }: { path: string }): Promise<FsListing> => ({
      workspace: "/w",
      path,
      entries: path === "" ? [file("a.ts")] : [],
      truncated: false,
    });
    for (let index = 0; index < WORKSPACE_INDEXES_MAX * 3; index += 1) {
      await loadWorkspaceFiles({ host: "h", workspace: `/w${index}` }, lister);
    }
    expect(workspaceIndexCount()).toBe(WORKSPACE_INDEXES_MAX);
    const newest = `/w${WORKSPACE_INDEXES_MAX * 3 - 1}`;
    expect(readWorkspaceFilesCache({ host: "h", workspace: newest })?.files).toEqual(["a.ts"]);
    expect(readWorkspaceFilesCache({ host: "h", workspace: "/w0" })).toBeNull();
  });
});
