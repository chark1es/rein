// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { rankFilePaths } from "@/lib/composerMenu";
import { ensureNamespaces } from "@/lib/i18n";

type Answer = { type: "fs_files"; paths: string[]; truncated: boolean };
type Asked = { query: string; answer: (answer: Answer) => void; fail: (error: Error) => void };

const daemon = vi.hoisted(() => ({ asked: [] as unknown[] }));
const asked = daemon.asked as Asked[];

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    fsFindFiles: true,
    request: (body: { type: string; query: string }) =>
      new Promise((resolve, reject) => {
        if (body.type !== "fs_find_files") throw new Error(`unexpected ${body.type}`);
        daemon.asked.push({ query: body.query, answer: resolve, fail: reject });
      }),
  }),
}));

import { clearWorkspaceFilesCache, useWorkspaceFiles } from "./workspaceFiles";

await ensureNamespaces(["composer"]);

function picker(query = "", workspace = "/work") {
  const initialProps: { query: string; workspace: string; open?: boolean } = { query, workspace };
  return renderHook(
    (props: typeof initialProps) =>
      useWorkspaceFiles(
        { host: "host_1", workspace: props.workspace },
        props.open ?? true,
        props.query,
      ),
    { initialProps },
  );
}

/** Lets the wait before asking pass. */
const rest = () => act(async () => vi.advanceTimersByTime(60));

const reply = (index: number, paths: string[], truncated = false) =>
  act(async () => asked[index]?.answer({ type: "fs_files", paths, truncated }));

beforeEach(() => {
  vi.useFakeTimers();
  asked.length = 0;
  clearWorkspaceFilesCache();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("files the daemon finds by name (ADR-256)", () => {
  it("asks for the text once typing rests, and finds a file past the old walk's depth", async () => {
    const { result, rerender } = picker();
    await rest();
    await reply(0, ["README.md"], true);
    for (const query of ["i", "in", "inv"]) {
      rerender({ query, workspace: "/work" });
      await act(async () => vi.advanceTimersByTime(20));
    }
    expect(result.current.loading).toBe(true);
    await rest();
    expect(asked.map((request) => request.query)).toEqual(["", "inv"]);
    const deep = "a/b/c/d/e/f/g/h/i/j/Invoice.java";
    await reply(1, [deep]);
    expect(result.current).toMatchObject({ loading: false, truncated: false, error: null });
    expect(rankFilePaths(result.current.files, "inv")).toEqual([deep]);
  });

  it("a late answer never puts a row under newer text", async () => {
    const { result, rerender } = picker("foo");
    await rest();
    rerender({ query: "bar", workspace: "/work" });
    await rest();
    await reply(1, ["src/bar.ts"]);
    await reply(0, ["src/foo.ts"]);
    expect(result.current.loading).toBe(false);
    expect(rankFilePaths(result.current.files, "bar")).toEqual(["src/bar.ts"]);
  });

  it("asks nothing more while a whole answer covers what is typed", async () => {
    const { result, rerender } = picker("comp");
    await rest();
    await reply(0, ["src/composer.ts", "src/compose.ts"]);
    rerender({ query: "compose", workspace: "/work" });
    await rest();
    expect(asked).toHaveLength(1);
    expect(result.current.loading).toBe(false);
    // Shorter text can match more.
    rerender({ query: "com", workspace: "/work" });
    await rest();
    expect(asked).toHaveLength(2);
  });

  it("asks again when the menu opens again, and forgets a file that is gone", async () => {
    const { result, rerender } = picker("note");
    await rest();
    await reply(0, ["note-a.md", "note-b.md"]);
    rerender({ query: "note", workspace: "/work", open: false });
    rerender({ query: "note", workspace: "/work", open: true });
    await rest();
    expect(result.current.files).toEqual(["note-a.md", "note-b.md"]);
    await reply(1, ["note-b.md"]);
    expect(result.current.files).toEqual(["note-b.md"]);
  });

  it("never shows another workspace's files", async () => {
    const { result, rerender } = picker("a", "/one");
    await rest();
    rerender({ query: "a", workspace: "/two" });
    expect(result.current).toMatchObject({ files: [], loading: true });
    await reply(0, ["a-in-one.ts"]);
    expect(result.current).toMatchObject({ files: [], loading: true });
  });

  it("shows the daemon's reason and asks again for other text", async () => {
    const { result, rerender } = picker("a");
    await rest();
    await act(async () => asked[0]?.fail(new Error("Not an authorised workspace root.")));
    expect(result.current).toMatchObject({
      loading: false,
      error: "Not an authorised workspace root.",
    });
    rerender({ query: "ab", workspace: "/work" });
    await rest();
    await reply(1, ["ab.ts"]);
    expect(result.current).toMatchObject({ files: ["ab.ts"], error: null });
  });
});
