// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { FsFileContent, ThreadSummary, Usage } from "@/gen";
import type { EventEnvelope } from "@/lib/client/types";
import { useHtmlPreview } from "./useHtmlPreview";

const state = vi.hoisted(() => ({
  requests: [] as unknown[],
  onEvent: null as ((envelope: EventEnvelope) => void) | null,
  appListeners: new Set<(envelope: EventEnvelope) => void>(),
  read: null as null | ((path: string) => FsFileContent | Error),
  prepare: null as null | ((html: string) => Promise<{ url: string } | null>),
  release: null as null | ((url: string | null) => Promise<void>),
  /** Tells the hook that a watch is back after changes nobody sent. */
  missed: null as (() => void) | null,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({
    request: async (request: unknown) => {
      state.requests.push(request);
      const file = state.read?.(String((request as { path?: string }).path));
      if (file instanceof Error) throw file;
      if (!file) throw new Error("no reader");
      return { type: "fs_file", file };
    },
    // A client's own listeners die with that client when the transport is
    // rebuilt; the app-level ones below do not.
    onEvent: (listener: (envelope: EventEnvelope) => void) => {
      state.onEvent = listener;
      return () => {
        state.onEvent = null;
      };
    },
  }),
  onAppEvent: (listener: (envelope: EventEnvelope) => void) => {
    state.appListeners.add(listener);
    return () => {
      state.appListeners.delete(listener);
    };
  },
}));

/** Replaces the transport client the way a sign-in or machine switch does. */
function replaceClient(): void {
  state.onEvent = null;
}

/** Delivers an event on the app bus, which outlives every client. */
function appEvent(event: EventEnvelope): void {
  for (const listener of [...state.appListeners]) listener(event);
}

vi.mock("@/lib/client/fsWatch", () => ({
  retainWorkspaceWatch: (_host: string, _workspace: string, onMissed?: () => void) => {
    state.missed = onMissed ?? null;
    return () => {
      state.missed = null;
    };
  },
}));

vi.mock("./previewFrame", () => ({
  preparePreviewFrame: (html: string) => state.prepare?.(html) ?? Promise.resolve(null),
  releasePreviewFrame: (url: string | null) => state.release?.(url) ?? Promise.resolve(),
}));

const usage: Usage = {
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  cost_micros: 0,
  duration_ms: 0,
  generation_ms: 0,
  tps: 0,
};

const thread: ThreadSummary = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Write the report",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "working",
  placed_by_user: false,
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  agent_state: "done",
  usage,
  ttft_ms: null,
  context_window: null,
  context_fill_percent: null,
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
  resume_at: null,
  rewind: "handoff",
  file_rewind: false,
  limit: null,
  queued_count: 0,
  queue_revision: 0,
  steer: true,
};

function htmlFile(path: string, content: string): FsFileContent {
  return {
    path,
    content,
    etag: "etag",
    encoding: "utf-8",
    size_bytes: new TextEncoder().encode(content).length,
    binary: false,
    truncated: false,
    bytes_base64: null,
    bytes_omitted: null,
    content_omitted: null,
    modified_at: null,
    hint: null,
  };
}

function Harness({ path }: { path: string | null }) {
  const preview = useHtmlPreview(thread, path);
  return (
    <p data-testid="state">{preview.document ? "loaded" : preview.failure ? "failed" : "empty"}</p>
  );
}

let roots: ReturnType<typeof createRoot>[] = [];

function render(path: string | null) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => root.render(<Harness path={path} />));
  roots.push(root);
  return { container, root };
}

/** Lets queued promise callbacks run inside act. */
async function flush(times = 4): Promise<void> {
  await act(async () => {
    for (let index = 0; index < times; index += 1) await Promise.resolve();
  });
}

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  state.requests.length = 0;
  state.onEvent = null;
  state.appListeners.clear();
  state.read = (path) => htmlFile(path, "<p>hi</p>");
  state.prepare = async () => ({ url: "rein-preview://localhost/abc" });
  state.release = async () => undefined;
  state.missed = null;
});

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  document.body.innerHTML = "";
});

describe("useHtmlPreview document lifetime", () => {
  it("releases a prepared URL when the load is cancelled while the shell answers", async () => {
    let resolvePrepare: ((frame: { url: string }) => void) | null = null;
    state.prepare = () =>
      new Promise((resolve) => {
        resolvePrepare = resolve;
      });
    const release = vi.fn(async () => undefined);
    state.release = release;

    const { root } = render("reports/page.html");
    await flush();
    expect(state.requests.length).toBeGreaterThan(0);
    expect(resolvePrepare).not.toBeNull();

    act(() => root.unmount());
    roots = [];

    act(() => resolvePrepare?.({ url: "rein-preview://localhost/abc" }));
    await flush();
    expect(release).toHaveBeenCalledWith("rein-preview://localhost/abc");
  });
});

describe("useHtmlPreview recovery", () => {
  it("reloads when a failed document is recreated on disk", async () => {
    vi.useFakeTimers();
    try {
      let missing = true;
      state.read = (path) => (missing ? new Error("not found") : htmlFile(path, "<p>back</p>"));
      const { container } = render("reports/page.html");
      await flush();
      expect(container.querySelector('[data-testid="state"]')?.textContent).toBe("failed");

      missing = false;
      act(() => {
        appEvent({
          seq: 1,
          event: { type: "fs_changed", workspace: "/work", path: "reports/page.html" },
          replayed: false,
        } as EventEnvelope);
      });
      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      await flush();
      expect(container.querySelector('[data-testid="state"]')?.textContent).toBe("loaded");
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps reloading after the client that loaded it is replaced", async () => {
    vi.useFakeTimers();
    try {
      const { container } = render("reports/page.html");
      await flush();
      const before = state.requests.length;
      expect(before).toBeGreaterThan(0);

      // The transport is rebuilt (sign-in, pairing, machine switch, recovery):
      // the old client and its listeners are gone.
      replaceClient();
      state.read = (path) => htmlFile(path, "<p>changed</p>");
      act(() => {
        appEvent({
          seq: 2,
          event: { type: "fs_changed", workspace: "/work", path: "reports/page.html" },
          replayed: false,
        } as EventEnvelope);
      });
      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      await flush();
      expect(state.requests.length).toBeGreaterThan(before);
      expect(container.querySelector('[data-testid="state"]')?.textContent).toBe("loaded");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("useHtmlPreview during its first load", () => {
  it("reads again a page that changed before its files were known", async () => {
    const page = "reports/page.html";
    let pages = 0;
    let changed = false;
    state.read = (path) => {
      expect(state.missed).not.toBeNull();
      if (path === page) {
        pages += 1;
        return htmlFile(path, '<link rel="stylesheet" href="style.css"><p>hi</p>');
      }
      if (!changed) {
        changed = true;
        appEvent({
          seq: 1,
          event: { type: "fs_changed", workspace: "/work", path: page },
          replayed: false,
        } as EventEnvelope);
      }
      return htmlFile(path, "p { color: red }");
    };
    const { container } = render(page);
    for (let index = 0; index < 5; index += 1) await flush();
    expect(changed).toBe(true);
    expect(pages).toBe(2);
    expect(container.querySelector('[data-testid="state"]')?.textContent).toBe("loaded");
  });
});

describe("useHtmlPreview after a reconnect", () => {
  it("reads the file again once the watch is back", async () => {
    vi.useFakeTimers();
    try {
      const prepare = vi.fn(async () => ({ url: "rein-preview://localhost/abc" }));
      state.prepare = prepare;
      const { root } = render("reports/page.html");
      await flush();
      const before = state.requests.length;
      expect(before).toBeGreaterThan(0);

      act(() => state.missed?.());
      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      await flush();
      expect(state.requests.length).toBeGreaterThan(before);
      // No content changed. Keep the current frame and its form inputs.
      expect(prepare).toHaveBeenCalledTimes(1);

      state.read = (path) => htmlFile(path, "<p>changed</p>");
      act(() => state.missed?.());
      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      await flush();
      expect(prepare).toHaveBeenCalledTimes(2);

      act(() => root.unmount());
      roots = [];
      expect(state.missed).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("useHtmlPreview with batched file changes (ADR-209)", () => {
  async function reloadsAfter(event: Record<string, unknown>): Promise<boolean> {
    vi.useFakeTimers();
    try {
      state.read = (path) => htmlFile(path, "<p>one</p>");
      render("reports/page.html");
      await flush();
      const before = state.requests.length;
      expect(before).toBeGreaterThan(0);
      act(() => {
        appEvent({ seq: 3, event, replayed: false } as EventEnvelope);
      });
      await act(async () => {
        vi.advanceTimersByTime(250);
      });
      await flush();
      return state.requests.length > before;
    } finally {
      vi.useRealTimers();
    }
  }

  const batch = (paths: string[], rescan: boolean) => ({
    type: "fs_changed_batch",
    workspace: "/work",
    changes: paths.map((path) => ({ path, change: "modified" })),
    rescan,
    at: "2026-12-19T00:00:00Z",
  });

  it("reloads when a batch names the file", async () => {
    expect(await reloadsAfter(batch(["other.css", "reports/page.html"], false))).toBe(true);
  });

  it("reloads after a rescan, since the file may have changed", async () => {
    expect(await reloadsAfter(batch([], true))).toBe(true);
  });

  it("stays put when a batch names only other files", async () => {
    expect(await reloadsAfter(batch(["other.css", "reports/other.html"], false))).toBe(false);
  });
});
