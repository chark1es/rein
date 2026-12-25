// @vitest-environment jsdom
import type { ILink, Terminal } from "@xterm/xterm";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FsListing } from "@/gen";
import type { ReinClient } from "@/lib/client/client";

const opened = vi.hoisted(() => ({
  local: vi.fn((_uri: string, _thread?: string) => true),
  external: vi.fn(async (_uri: string) => undefined),
  ide: vi.fn((_path: string, _line?: number | null) => undefined),
}));
vi.mock("@/lib/browserLinks", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/browserLinks")>()),
  openLocalLink: opened.local,
}));
vi.mock("@/lib/platform/openExternal", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/openExternal")>()),
  openExternalUrl: opened.external,
}));
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  openInIde: opened.ide,
}));

import { fileMentions, openTerminalLink, terminalFileLinks } from "./terminal-links";
import { terminalBlock } from "./terminal-quote";

beforeEach(() => {
  opened.local.mockClear();
  opened.external.mockClear();
  opened.ide.mockClear();
});

describe("terminal web links", () => {
  it("opens localhost on the thread's computer and the rest in the browser", () => {
    openTerminalLink("http://localhost:5173/app", "thread_1");
    expect(opened.local).toHaveBeenCalledWith("http://localhost:5173/app", "thread_1");
    expect(opened.external).not.toHaveBeenCalled();
    openTerminalLink("https://github.com/login/device", "thread_1");
    expect(opened.external).toHaveBeenCalledWith("https://github.com/login/device");
    // Ctrl or Cmd asks for the system browser, as in a message.
    openTerminalLink("http://localhost:5173/", "thread_1", { ctrlKey: true, button: 0 });
    expect(opened.external).toHaveBeenLastCalledWith("http://localhost:5173/");
  });

  it("ignores anything a program links to that is not a web address", () => {
    for (const uri of ["file:///etc/passwd", "javascript:alert(1)", "vscode://x"]) {
      openTerminalLink(uri, "thread_1");
    }
    expect(opened.external).not.toHaveBeenCalled();
    expect(opened.local).not.toHaveBeenCalled();
  });
});

describe("file positions in output", () => {
  it.each([
    ["src/a.ts:12:5 - error TS2322", "src/a.ts", 12, "src/a.ts:12:5"],
    ["  --> crates/rein-vt/src/lib.rs:7:9", "crates/rein-vt/src/lib.rs", 7, null],
    ["    at run (/repo/src/a.ts:3:14)", "/repo/src/a.ts", 3, "/repo/src/a.ts:3:14"],
    ["src/a.ts(12,5): error TS2322", "src/a.ts", 12, "src/a.ts(12,5)"],
    ['  File "src/a.py", line 4, in main', "src/a.py", 4, 'File "src/a.py", line 4'],
    ["C:\\repo\\src\\a.rs:9:1: warning", "C:\\repo\\src\\a.rs", 9, null],
    ["main.go:3: undefined: x", "main.go", 3, "main.go:3"],
  ])("finds the one in %s", (text, path, line, linked) => {
    const [found, ...rest] = fileMentions(text);
    expect(rest).toEqual([]);
    expect(found).toMatchObject({ path, line });
    if (linked && found) {
      expect(text.slice(found.start, found.start + found.length)).toBe(linked);
    }
  });

  it.each([
    "Local: http://localhost:5173/",
    "12:34:56 started",
    "listening on 127.0.0.1:8080",
    "example.com:443",
    "error: 3 problems",
  ])("finds none in %s", (text) => {
    expect(fileMentions(text)).toEqual([]);
  });
});

/** A buffer of `cols` columns that wraps `text`, one cell per character. */
function screen(text: string, cols: number): Terminal {
  const rows = text.match(new RegExp(`.{1,${cols}}`, "g")) ?? [];
  const getLine = (y: number) => {
    const row = rows[y];
    if (row === undefined) return undefined;
    return {
      isWrapped: y > 0,
      length: row.length,
      getCell: (x: number) => ({ getWidth: () => 1, getChars: () => row[x] ?? "" }),
    };
  };
  return { buffer: { active: { getLine } } } as unknown as Terminal;
}

function filesClient(files: string[]) {
  const asked: string[] = [];
  const client = {
    request: async (body: { path: string }) => {
      asked.push(body.path);
      const listing: FsListing = {
        workspace: "/repo",
        path: body.path,
        entries: files.map((path) => ({
          name: path.split("/").at(-1) ?? path,
          path,
          kind: "file",
          size_bytes: 1,
          modified_at: null,
          git_status: null,
        })),
        truncated: false,
      };
      return { type: "fs_listing", listing };
    },
  } as unknown as ReinClient;
  return { client, asked };
}

function linksOn(term: Terminal, client: ReinClient, y = 1): Promise<ILink[] | undefined> {
  const provider = terminalFileLinks(term, { client, host: "host_1", workspace: "/repo" });
  return new Promise((resolve) => provider.provideLinks(y, resolve));
}

describe("terminal file links", () => {
  it("links a file the workspace has, across a wrapped line, and opens it at the line", async () => {
    const { client, asked } = filesClient(["src/a.ts"]);
    // `src/a.ts:12:5` starts at column 5 and wraps after ten columns.
    const links = await linksOn(screen("err src/a.ts:12:5 x", 10), client, 2);
    expect(asked).toEqual(["src"]);
    expect(links).toHaveLength(1);
    expect(links?.[0]?.range).toEqual({ start: { x: 5, y: 1 }, end: { x: 7, y: 2 } });
    links?.[0]?.activate({} as MouseEvent, "");
    expect(opened.ide).toHaveBeenCalledWith("src/a.ts", 12);
  });

  it("links nothing that is missing or outside the workspace", async () => {
    const { client, asked } = filesClient(["src/a.ts"]);
    expect(await linksOn(screen("src/gone.ts:1 /etc/hosts:2", 80), client)).toEqual([]);
    // A file outside is not looked up at all.
    expect(asked).toEqual(["src"]);
    expect(await linksOn(screen("all good", 80), client)).toBeUndefined();
  });
});

describe("output added to the chat", () => {
  it("fences the text under the terminal's name", () => {
    expect(terminalBlock("zsh", "\nnpm ERR!   \r\nmissing script\n")).toBe(
      "From the terminal (zsh):\n```\nnpm ERR!\nmissing script\n```\n\n",
    );
    expect(terminalBlock("zsh", "a ```` b")).toContain("\n`````\na ```` b\n`````\n");
  });
});
