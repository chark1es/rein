// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { LocalServersView, ProjectActionRun } from "@/gen";
import type { ReinClient } from "@/lib/client/client";

let route: { kind: string; threadId?: string };
const client = { isMock: false, localServers: true } as unknown as ReinClient;

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => client,
  getState: () => ({ ui: { route } }),
}));
const openLocalLink = vi.fn();
vi.mock("@/lib/browserLinks", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/browserLinks")>()),
  openLocalLink: (url: string) => openLocalLink(url),
}));
const openExternalUrl = vi.fn();
vi.mock("@/lib/platform/openExternal", () => ({
  openExternalUrl: (url: string) => openExternalUrl(url),
}));

/** What the computer reports about the thread's servers, and to whom. */
let listener: ((view: LocalServersView) => void) | null;
const released = vi.fn();
vi.mock("@/features/servers/serversStore", () => ({
  holdServers: (
    _client: ReinClient,
    _threadId: string,
    onView: (view: LocalServersView) => void,
  ) => {
    listener = onView;
    return released;
  },
}));

import { openRunPreview, PREVIEW_WAIT_MS, resetRunPreviewForTests } from "./runPreview";
import { putRun, resetProjectConfigForTests } from "./store";

function run(patch: Partial<ProjectActionRun> = {}): ProjectActionRun {
  return {
    run_id: "run_1",
    host: "host_1",
    thread_id: "thread_1",
    action: "Dev",
    command: "bun dev",
    trigger: "manual",
    cwd: "/work",
    terminal_id: "term_1",
    started_at: "2026-01-01T00:00:00Z",
    preview_url: "http://localhost:3000/app",
    open_preview: true,
    ...patch,
  };
}

function servers(...ports: number[]): LocalServersView {
  return {
    thread_id: "thread_1",
    servers: ports.map((port) => ({ port })),
    discovery: "on",
    tunnel: "available",
  } as unknown as LocalServersView;
}

beforeEach(() => {
  vi.useFakeTimers();
  route = { kind: "thread", threadId: "thread_1" };
  listener = null;
  resetRunPreviewForTests();
  resetProjectConfigForTests();
  openLocalLink.mockClear();
  openExternalUrl.mockClear();
  released.mockClear();
});

afterEach(() => vi.useRealTimers());

describe("openRunPreview", () => {
  it("opens the page once its server listens, and only once", () => {
    openRunPreview(run(), client);
    listener?.(servers());
    listener?.(servers(5173));
    expect(openLocalLink).not.toHaveBeenCalled();
    listener?.(servers(3000, 5173));
    listener?.(servers(3000));
    expect(openLocalLink.mock.calls).toEqual([["http://localhost:3000/app"]]);
    expect(released).toHaveBeenCalledTimes(1);
  });

  it("opens nothing for an action that does not ask, or away from its thread", () => {
    openRunPreview(run({ open_preview: false }), client);
    expect(listener).toBeNull();
    openRunPreview(run(), client);
    route = { kind: "settings" };
    listener?.(servers(3000));
    expect(openLocalLink).not.toHaveBeenCalled();
    expect(released).toHaveBeenCalledTimes(1);
  });

  it("stops waiting when the run fails or the server never comes", () => {
    openRunPreview(run(), client);
    putRun(run({ exit: { status: 1, signal: null, at: "2026-01-01T00:00:01Z" } }), client);
    listener?.(servers(3000));
    expect(openLocalLink).not.toHaveBeenCalled();

    openRunPreview(run({ run_id: "run_2" }), client);
    vi.advanceTimersByTime(PREVIEW_WAIT_MS);
    listener?.(servers(3000));
    expect(openLocalLink).not.toHaveBeenCalled();
    expect(released).toHaveBeenCalledTimes(2);
  });

  it("sends a page elsewhere to the browser only for a person's own run", () => {
    const away = { preview_url: "https://staging.example.com/" };
    openRunPreview(run({ ...away, trigger: "worktree_create" }), client);
    expect(openExternalUrl).not.toHaveBeenCalled();
    openRunPreview(run({ ...away, run_id: "run_2" }), client);
    expect(openExternalUrl.mock.calls).toEqual([["https://staging.example.com/"]]);
  });
});
