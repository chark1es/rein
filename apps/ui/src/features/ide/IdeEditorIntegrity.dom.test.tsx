// @vitest-environment jsdom
// The real editor wired to the real session, as the pane wires them: whatever
// the person does with Undo, Save writes only what they typed in that file,
// with the file's own line endings.

import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { FsFileContent, HostId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

import { CodeEditor, type EditorSnapshots } from "./CodeEditor";
import { type IdeSession, useIdeSession, type WorkspaceOption } from "./useIdeSession";

await ensureNamespaces(["ide"]);

type Request = { type: string; path?: string; content?: string; base_etag?: string | null };

const daemon = vi.hoisted(() => ({
  files: {} as Record<string, string>,
  requests: [] as Request[],
  /** The next write is refused because the file changed to this text. */
  conflict: null as string | null,
  /** The etag each file got from its last accepted write. */
  etags: {} as Record<string, string>,
  /** The session's daemon event listeners, to deliver watcher events. */
  listeners: [] as ((envelope: { event: unknown }) => void)[],
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    request: async (request: Request) => {
      daemon.requests.push(request);
      switch (request.type) {
        case "fs_list":
          return {
            type: "fs_listing",
            listing: { workspace: "/work", path: "", entries: [], truncated: false },
          };
        case "fs_read":
          return { type: "fs_file", file: file(request.path ?? "") };
        case "fs_write": {
          const path = request.path ?? "";
          if (daemon.conflict !== null) {
            const theirs = daemon.conflict;
            daemon.conflict = null;
            daemon.files[path] = theirs;
            return {
              type: "fs_written",
              result: {
                path,
                etag: `etag-${path}`,
                size_bytes: theirs.length,
                modified_at: null,
                conflict: {
                  expected_etag: request.base_etag ?? null,
                  current_etag: "etag-theirs",
                  current_content: theirs,
                  current_encoding: "utf-8",
                },
              },
            };
          }
          daemon.files[path] = request.content ?? "";
          daemon.etags[path] = `etag-${daemon.requests.length}`;
          return {
            type: "fs_written",
            result: {
              path,
              etag: daemon.etags[path],
              size_bytes: request.content?.length ?? 0,
              modified_at: null,
              conflict: null,
            },
          };
        }
        default:
          throw new Error(`unexpected request ${request.type}`);
      }
    },
    onEvent: (listener: (envelope: { event: unknown }) => void) => {
      daemon.listeners.push(listener);
      return () => {
        daemon.listeners = daemon.listeners.filter((entry) => entry !== listener);
      };
    },
  }),
}));

vi.mock("@/lib/client/fsWatch", () => ({
  retainWorkspaceWatch: () => () => undefined,
}));

function file(path: string): FsFileContent {
  const content = daemon.files[path] ?? "";
  return {
    path,
    content,
    etag: daemon.etags[path] ?? `etag-${path}`,
    encoding: "utf-8",
    size_bytes: content.length,
    binary: false,
    truncated: false,
    bytes_base64: null,
    bytes_omitted: null,
    content_omitted: null,
    modified_at: null,
    hint: null,
  };
}

let project = 0;
let latest: IdeSession | null = null;

/** The pane's wiring of the editor to the session, without the rest of the pane. */
function Pane({ workspace }: { workspace: WorkspaceOption }) {
  const session = useIdeSession(workspace);
  latest = session;
  const snapshots = useRef<EditorSnapshots>(new Map());
  const active = session.active;
  if (!active || active.loading) return null;
  return (
    <CodeEditor
      path={active.path}
      documentKey={`${session.state.workspaceKey ?? ""}\u0000${active.path}`}
      snapshots={snapshots.current}
      content={active.content}
      readOnly={false}
      revealLine={null}
      revealNonce={0}
      revision={active.diskRevision}
      onChange={(content) => session.setTabContent(active.path, content)}
      onSave={() => undefined}
      onCursor={() => undefined}
    />
  );
}

beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 };
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect }) as DOMRect;
  Element.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

beforeEach(() => {
  project += 1;
  daemon.files = {};
  daemon.requests = [];
  daemon.conflict = null;
  daemon.etags = {};
  daemon.listeners = [];
  latest = null;
});

afterEach(() => cleanup());

async function flush(): Promise<void> {
  await act(async () => {
    for (let index = 0; index < 8; index += 1) await Promise.resolve();
  });
}

async function mount(): Promise<HTMLElement> {
  const workspace: WorkspaceOption = {
    path: `/work-${project}`,
    host: "host_1" as HostId,
    threadId: null,
    threadTitle: null,
    turnId: null,
    harness: null,
  };
  const { container } = render(<Pane workspace={workspace} />);
  await flush();
  return container;
}

async function open(path: string): Promise<void> {
  await act(async () => latest?.openFile(path));
  await flush();
}

function editorView(container: HTMLElement): EditorView {
  const element = container.querySelector(".cm-editor");
  const found = element ? EditorView.findFromDOM(element as HTMLElement) : null;
  if (!found) throw new Error("no editor");
  return found;
}

function undoKey(container: HTMLElement): void {
  act(() => {
    fireEvent.keyDown(editorView(container).contentDOM, { key: "z", code: "KeyZ", ctrlKey: true });
  });
}

function type(container: HTMLElement, insert: string): void {
  const view = editorView(container);
  act(() => {
    view.dispatch({ changes: { from: view.state.doc.length, insert }, userEvent: "input.type" });
  });
}

async function save(path: string): Promise<void> {
  await act(async () => {
    await latest?.saveTab(path);
  });
  await flush();
}

/** The workspace watcher reports a change to `path`, as after a rename into place. */
async function changedOnDisk(path: string): Promise<void> {
  await act(async () => {
    for (const listener of daemon.listeners) {
      listener({
        event: { type: "fs_changed", workspace: `/work-${project}`, path, change: "modified" },
      });
    }
  });
  await flush();
}

function writes(): Request[] {
  return daemon.requests.filter((request) => request.type === "fs_write");
}

describe("Save never writes text the file did not hold", () => {
  it("writes nothing after Undo in a tab switched to", async () => {
    daemon.files = { "a.ts": "alpha\n", "b.ts": "beta\n" };
    const container = await mount();
    await open("a.ts");
    await open("b.ts");
    undoKey(container);
    await save("b.ts");
    expect(writes()).toEqual([]);
    expect(latest?.active?.content).toBe("beta\n");
  });

  it("writes nothing after Undo in a file just opened", async () => {
    daemon.files = { "a.ts": "alpha\n" };
    const container = await mount();
    await open("a.ts");
    undoKey(container);
    await save("a.ts");
    expect(writes()).toEqual([]);
  });

  it("writes nothing after taking their version and pressing Undo", async () => {
    daemon.files = { "a.ts": "base\n" };
    const container = await mount();
    await open("a.ts");
    type(container, "mine");
    daemon.conflict = "theirs\n";
    await save("a.ts");
    expect(latest?.state.conflict?.theirs).toBe("theirs\n");
    await act(async () => latest?.resolveConflictTakeTheirs());
    await flush();
    daemon.requests = [];
    undoKey(container);
    undoKey(container);
    await save("a.ts");
    expect(writes()).toEqual([]);
    expect(latest?.active?.content).toBe("theirs\n");
  });

  it("writes nothing after taking their identical version and pressing Undo", async () => {
    // The agent made the same edit: the text matches, but the file is newer.
    daemon.files = { "a.ts": "base\n" };
    const container = await mount();
    await open("a.ts");
    type(container, "X");
    daemon.conflict = "base\nX";
    await save("a.ts");
    expect(latest?.state.conflict?.theirs).toBe("base\nX");
    await act(async () => latest?.resolveConflictTakeTheirs());
    await flush();
    daemon.requests = [];
    undoKey(container);
    await save("a.ts");
    expect(writes()).toEqual([]);
    expect(latest?.active?.content).toBe("base\nX");
  });

  it("keeps unsaved edits when a search hit opens the same file", async () => {
    daemon.files = { "a.ts": "one\ntwo\n" };
    const container = await mount();
    await open("a.ts");
    type(container, "mine");
    daemon.requests = [];
    await act(async () => latest?.openFile("a.ts", 2));
    await flush();
    expect(daemon.requests.filter((request) => request.type === "fs_read")).toEqual([]);
    expect(latest?.active?.content).toBe("one\ntwo\nmine");
    expect(latest?.active?.revealLine).toBe(2);
    expect(editorView(container).state.doc.toString()).toBe("one\ntwo\nmine");
  });

  it("keeps CRLF after a save with no line break and an Undo", async () => {
    daemon.files = { "a.bat": "a\r\nb\r\n" };
    const container = await mount();
    await open("a.bat");
    const view = editorView(container);
    act(() => {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: "a" },
        userEvent: "input.type",
      });
    });
    await save("a.bat");
    undoKey(container);
    await save("a.bat");
    expect(writes().map((request) => request.content)).toEqual(["a", "a\r\nb\r\n"]);
  });

  it("keeps Undo and CRLF when the watcher reports the editor's own save late", async () => {
    daemon.files = { "a.bat": "a\r\nb\r\n" };
    const container = await mount();
    await open("a.bat");
    const view = editorView(container);
    act(() => {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: "a" },
        userEvent: "input.type",
      });
    });
    await save("a.bat");
    const revision = latest?.active?.diskRevision;
    daemon.requests = [];
    await changedOnDisk("a.bat");
    // The reread happened and found the acknowledged write.
    expect(daemon.requests.map((request) => request.type)).toEqual(["fs_read"]);
    expect(latest?.active?.diskRevision).toBe(revision);
    undoKey(container);
    expect(editorView(container).state.doc.toString()).toBe("a\nb\n");
    await save("a.bat");
    expect(writes().map((request) => request.content)).toEqual(["a\r\nb\r\n"]);
    // Adding the lines back by hand after another save also writes CRLF.
    act(() => {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: "a" },
        userEvent: "input.type",
      });
    });
    await save("a.bat");
    await changedOnDisk("a.bat");
    type(container, "\nb\nc\n");
    await save("a.bat");
    expect(writes().map((request) => request.content)).toEqual([
      "a\r\nb\r\n",
      "a",
      "a\r\nb\r\nc\r\n",
    ]);
  });

  it("keeps CRLF when an edited CRLF file is saved", async () => {
    daemon.files = { "a.bat": "echo one\r\necho two\r\n" };
    const container = await mount();
    await open("a.bat");
    expect(latest?.active?.content).toBe("echo one\r\necho two\r\n");
    type(container, "echo three\n");
    await save("a.bat");
    expect(writes().map((request) => request.content)).toEqual([
      "echo one\r\necho two\r\necho three\r\n",
    ]);
  });
});
