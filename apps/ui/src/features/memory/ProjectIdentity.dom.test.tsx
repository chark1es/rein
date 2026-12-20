// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MemoryRequest, ResponseBody } from "@/gen";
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

import { MemoryPage } from "./MemoryPage";
import {
  applyMemoryEvent,
  resetMemoryStoreForTests,
  saveMemorySettings,
  setMemoryRequesterForTests,
} from "./store";

await ensureNamespaces(["memory"]);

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
    expect(list.textContent).toContain("A checkout of rein is the fork github.com/me/rein.");
    fireEvent.click(within(list).getByRole("button", { name: "Link to rein" }));
    await waitFor(() =>
      expect(projectActions()).toContainEqual({
        type: "project",
        action: { action: "link", anchor: "path:0123abcd", project_id: REIN },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Keep this fork's notes separate" }));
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
    // The page reads settings when it opens: this device holds approve only.
    backend.editable = false;
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "Project suggestions" });
    await waitFor(() => expect(within(list).queryByRole("button", { name: "Merge" })).toBeNull());
    fireEvent.click(within(list).getByRole("button", { name: "Not now" }));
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
