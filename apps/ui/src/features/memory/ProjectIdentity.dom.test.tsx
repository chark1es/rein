// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { InstructionLayer, InstructionsRequest, MemoryRequest, ResponseBody } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { MockMemory } from "@/lib/client/mockMemory";
import { ensureNamespaces } from "@/lib/i18n";
import en from "@/lib/i18n/locales/en/memory.json";
import es from "@/lib/i18n/locales/es/memory.json";
import ja from "@/lib/i18n/locales/ja/memory.json";
import zh from "@/lib/i18n/locales/zh-CN/memory.json";

const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  clientFor: () => client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({ connection: { status: "online" }, daemonMachineId: null }),
  onClientChange: () => () => {},
  pushToast: vi.fn(),
  navigate: vi.fn(),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      connection: { status: "online" },
      ui: { route: { kind: "inbox" } },
      focus: "local",
      machines: {},
    }),
}));

const screenSize = vi.hoisted(() => ({ phone: false }));
vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => screenSize.phone }));

import { LayerEditor } from "@/features/instructions/LayerEditor";
import { setInstructionsRequesterForTests } from "@/features/instructions/store";
import type { ReinClient } from "@/lib/client/client";
import { saveMemorySettings } from "./changes";
import { MemoryPage } from "./MemoryPage";
import {
  applyMemoryEvent,
  loadMemorySettings,
  resetMemoryStoreForTests,
  setMemoryRequesterForTests,
} from "./store";

await ensureNamespaces(["memory", "instructions", "thread"]);

const REIN = "git:3f9a1c0e7d2b4a6f8e1c3b5d7f9a1c0e7d2b4a6f";
const CONNECT = "git:8b2e4d6f0a1c3e5f7b9d2a4c6e8f0b1d3f5a7c9e";

let backend: MockMemory;
let requests: MemoryRequest[];

function useBackend(): void {
  backend = new MockMemory();
  requests = [];
  setMemoryRequesterForTests(
    (request) =>
      new Promise<ResponseBody>((resolve, reject) => {
        requests.push(request);
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: (event) => queueMicrotask(() => applyMemoryEvent(event)),
          threadTitle: () => null,
        });
      }),
  );
}

async function turnOn(): Promise<void> {
  await act(async () => {
    await saveMemorySettings({ enabled: true });
  });
}

function projectActions(): MemoryRequest[] {
  return requests.filter((request) => request.type === "project");
}

beforeEach(() => {
  screenSize.phone = false;
  resetMemoryStoreForTests();
  useBackend();
});

afterEach(() => {
  cleanup();
  setMemoryRequesterForTests(null);
  setInstructionsRequesterForTests(null);
  resetMemoryStoreForTests();
});

describe("project identity on the Memory page", () => {
  it("shows no suggestion when there is none", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    expect(screen.queryByRole("list", { name: "Project suggestions" })).toBeNull();
  });

  it("suggests a merge and merges only when asked", async () => {
    backend.hints = [{ kind: "merge", subject: CONNECT, target: REIN }];
    await turnOn();
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "Project suggestions" });
    expect(list.textContent).toContain("rein-connect and rein look like one project.");
    expect(projectActions()).toEqual([]);
    fireEvent.click(within(list).getByRole("button", { name: "Merge" }));
    await waitFor(() =>
      expect(projectActions()).toEqual([
        { type: "project", action: { action: "merge", from: CONNECT, into: REIN } },
      ]),
    );
    await waitFor(() =>
      expect(screen.queryByRole("list", { name: "Project suggestions" })).toBeNull(),
    );
  });

  it("links a local checkout and keeps a fork apart with the right actions", async () => {
    backend.hints = [
      { kind: "link", subject: "path:0123abcd", target: REIN },
      { kind: "split", subject: REIN, target: "github.com/me/rein" },
    ];
    await turnOn();
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "Project suggestions" });
    // Which remote is the upstream is not known, so the hint names both.
    expect(list.textContent).toContain("rein has checkouts from two remotes");
    expect(list.textContent).toContain("If github.com/me/rein is a fork");
    fireEvent.click(within(list).getByRole("button", { name: "Link to rein" }));
    await waitFor(() =>
      expect(projectActions()).toContainEqual({
        type: "project",
        action: { action: "link", anchor: "path:0123abcd", project_id: REIN },
      }),
    );
    fireEvent.click(
      await screen.findByRole("button", { name: "Keep github.com/me/rein's notes separate" }),
    );
    await waitFor(() =>
      expect(projectActions()).toContainEqual({
        type: "project",
        action: { action: "split_fork", project_id: REIN, remote: "github.com/me/rein" },
      }),
    );
  });

  it("dismisses a suggestion, and a device without admin cannot merge", async () => {
    backend.hints = [{ kind: "merge", subject: CONNECT, target: REIN }];
    await turnOn();
    // This device holds approve only: settings say so on the next read.
    backend.editable = false;
    await act(async () => {
      await loadMemorySettings();
    });
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "Project suggestions" });
    // The list re-renders once the settings arrive: query it fresh each time.
    const suggestions = () => screen.getByRole("list", { name: "Project suggestions" });
    await waitFor(() =>
      expect(within(suggestions()).queryByRole("button", { name: "Merge" })).toBeNull(),
    );
    fireEvent.click(within(suggestions()).getByRole("button", { name: "Don't suggest again" }));
    await waitFor(() =>
      expect(projectActions()).toEqual([
        {
          type: "project",
          action: {
            action: "dismiss_hint",
            hint: { kind: "merge", subject: CONNECT, target: REIN },
          },
        },
      ]),
    );
  });

  it("moves the picked notes to another project", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("button", { name: "Move notes…" }));
    const dialog = await screen.findByRole("dialog", { name: "Move notes" });
    const notes = await within(dialog).findAllByRole("checkbox");
    expect(notes.length).toBeGreaterThan(1);
    // Every note starts picked; leave one out.
    fireEvent.click(notes[0] as HTMLElement);
    const submit = within(dialog).getByRole("button", {
      name: `Move ${notes.length - 1} ${notes.length - 1 === 1 ? "note" : "notes"}`,
    });
    fireEvent.click(submit);
    await waitFor(() => expect(projectActions()).toHaveLength(1));
    const [sent] = projectActions();
    expect(sent?.type === "project" && sent.action.action).toBe("move_notes");
    if (sent?.type === "project" && sent.action.action === "move_notes") {
      expect(sent.action.from).toBe(REIN);
      expect(sent.action.to).not.toBe(REIN);
      expect(sent.action.ids).toHaveLength(notes.length - 1);
    }
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Move notes" })).toBeNull());
  });

  it("lists every note of a project beyond the first page", async () => {
    await turnOn();
    const listed = await new Promise<ResponseBody>((resolve) => {
      backend.handle(
        {
          type: "list",
          filter: { project_key: REIN, statuses: ["active"] },
          cursor: null,
          limit: 1,
        },
        { ok: resolve, err: () => undefined, transient: () => undefined, threadTitle: () => null },
      );
    });
    const template = listed.type === "memory_page" ? listed.page.memories[0] : undefined;
    if (!template) throw new Error("the mock has a rein note");
    const many = Array.from({ length: 230 }, (_, index) => ({
      ...template,
      id: `mem_many_${String(index).padStart(3, "0")}`,
      title: `Note ${index}`,
    }));
    const inner = backend;
    setMemoryRequesterForTests(async (request) => {
      requests.push(request);
      if (request.type === "list" && request.filter?.project_key === REIN) {
        const start = Number(request.cursor ?? 0);
        const page = many.slice(start, start + 100);
        const next = start + 100 < many.length ? String(start + 100) : null;
        return {
          type: "memory_page",
          page: { memories: page, next_cursor: next, suggested_count: 0, needs_review_count: 0 },
        };
      }
      return new Promise<ResponseBody>((resolve, reject) =>
        inner.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: (event) => queueMicrotask(() => applyMemoryEvent(event)),
          threadTitle: () => null,
        }),
      );
    });
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("button", { name: "Move notes…" }));
    const dialog = await screen.findByRole("dialog", { name: "Move notes" });
    await waitFor(() => expect(within(dialog).getAllByRole("checkbox")).toHaveLength(230));
    expect(within(dialog).getByRole("button", { name: "Move 230 notes" })).toBeTruthy();
  });

  it("has every project string in all four languages", () => {
    const keys = (value: unknown, prefix = ""): string[] =>
      typeof value === "object" && value !== null
        ? Object.entries(value).flatMap(([key, inner]) =>
            keys(inner, prefix ? `${prefix}.${key}` : key),
          )
        : [prefix.replace(/_(one|many|other)$/, "")];
    const names = (locale: { projects: unknown }) => [...new Set(keys(locale.projects))].sort();
    for (const locale of [es, ja, zh]) {
      expect(names(locale)).toEqual(names(en));
    }
  });
});

describe("a merged project's instruction layers", () => {
  it("flags two layers and merges the other into this one", async () => {
    const puts: InstructionsRequest[] = [];
    let head: InstructionLayer = {
      project: { project_id: REIN, name: "rein" },
      body: "Use pnpm.",
      inherit_global: true,
      revision: 2,
      updated_at: "2026-12-19T10:00:00Z",
      merged_layers: [
        { project: { project_id: CONNECT, name: "rein-connect" }, body: "Use bun.", revision: 1 },
      ],
    };
    setInstructionsRequesterForTests(async (request) => {
      if (request.type === "get") return { type: "instruction_layer", layer: head };
      if (request.type !== "put") throw new Error(`unexpected ${request.type}`);
      puts.push(request);
      if (request.layer.kind === "project" && request.layer.project_id === REIN) {
        head = { ...head, body: request.body, revision: head.revision + 1, merged_layers: [] };
        return { type: "instruction_put", outcome: { outcome: "saved", layer: head } };
      }
      return {
        type: "instruction_put",
        outcome: { outcome: "saved", layer: { ...head, body: "", revision: 2 } },
      };
    });
    render(
      <LayerEditor
        client={client as unknown as ReinClient}
        layer={{ kind: "project", project_id: REIN }}
        project
        label="This project"
        placeholder=""
        editable
      />,
    );
    expect(await screen.findByText(/This merged project has two instruction layers/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Merge them here" }));
    await waitFor(() => expect(puts).toHaveLength(2));
    expect(puts[0]).toMatchObject({
      layer: { kind: "project", project_id: REIN },
      body: "Use pnpm.\n\nUse bun.",
      base_revision: 2,
    });
    expect(puts[1]).toMatchObject({
      layer: { kind: "project", project_id: CONNECT },
      body: "",
      base_revision: 1,
    });
    await waitFor(() => expect(screen.queryByText(/two instruction layers/)).toBeNull());
  });

  // Council A A3: the other project saved new text after the editor read it.
  // That text was not merged, so it is kept and named, never cleared at its
  // newer revision.
  it("keeps an alias layer that changed after it was read", async () => {
    const puts: InstructionsRequest[] = [];
    let head: InstructionLayer = {
      project: { project_id: REIN, name: "rein" },
      body: "Use pnpm.",
      inherit_global: true,
      revision: 2,
      updated_at: "2026-12-19T10:00:00Z",
      merged_layers: [
        { project: { project_id: CONNECT, name: "rein-connect" }, body: "Use bun.", revision: 1 },
      ],
    };
    const alias: InstructionLayer = {
      project: { project_id: CONNECT, name: "rein-connect" },
      body: "Use bun 2.",
      inherit_global: true,
      revision: 2,
      updated_at: "2026-12-19T11:00:00Z",
    };
    setInstructionsRequesterForTests(async (request) => {
      if (request.type === "get") return { type: "instruction_layer", layer: head };
      if (request.type !== "put") throw new Error(`unexpected ${request.type}`);
      puts.push(request);
      if (request.layer.kind === "project" && request.layer.project_id === REIN) {
        head = { ...head, body: request.body, revision: head.revision + 1 };
        return { type: "instruction_put", outcome: { outcome: "saved", layer: head } };
      }
      return { type: "instruction_put", outcome: { outcome: "stale", current: alias } };
    });
    render(
      <LayerEditor
        client={client as unknown as ReinClient}
        layer={{ kind: "project", project_id: REIN }}
        project
        label="This project"
        placeholder=""
        editable
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Merge them here" }));
    await waitFor(() => expect(puts).toHaveLength(2));
    // Give a retry the chance to happen: there must be none.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(puts).toHaveLength(2);
    expect(puts[1]).toMatchObject({
      layer: { kind: "project", project_id: CONNECT },
      body: "",
      base_revision: 1,
    });
  });

  it("tells an alias editor whose instructions apply, and names the one used when the head has none", async () => {
    const answer = (layer: InstructionLayer) => {
      setInstructionsRequesterForTests(async (request) => {
        if (request.type === "get") return { type: "instruction_layer", layer };
        throw new Error(`unexpected ${request.type}`);
      });
    };
    answer({
      project: { project_id: CONNECT, name: "rein-connect" },
      body: "Use bun.",
      inherit_global: true,
      revision: 1,
      updated_at: null,
      merged_layers: [],
      merged_into: { project_id: REIN, name: "rein" },
    });
    const editor = (id: string) => (
      <LayerEditor
        client={client as unknown as ReinClient}
        layer={{ kind: "project", project_id: id }}
        project
        label="This project"
        placeholder=""
        editable
      />
    );
    const view = render(editor(CONNECT));
    expect(
      await screen.findByText(
        "This project is merged into rein, so rein's instructions apply here.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Merge them here" })).toBeNull();
    view.unmount();
    answer({
      project: { project_id: REIN, name: "rein" },
      body: "",
      inherit_global: true,
      revision: 0,
      updated_at: null,
      merged_layers: [
        { project: { project_id: CONNECT, name: "rein-connect" }, body: "Use bun.", revision: 3 },
        { project: { project_id: "git:old", name: "old" }, body: "Use npm.", revision: 1 },
      ],
      merged_into: null,
    });
    render(editor(REIN));
    expect(
      await screen.findByText(/so those of rein-connect apply \(the newest\); those of old do not/),
    ).toBeTruthy();
  });
});
