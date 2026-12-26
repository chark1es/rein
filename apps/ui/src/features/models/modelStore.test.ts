import { beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessModelCatalog } from "@/gen";
import { emitHarnessModelsFrame } from "@/lib/client/frames";

/** The client the frames arrive on; no front is set here, so all are delivered. */
const SOURCE = {};

const { request, app } = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const clientListeners = new Set<() => void>();
  let status = "connecting";
  return {
    request: vi.fn(),
    app: {
      listeners,
      clientListeners,
      /** Another computer comes to the front, as `focusMachine` does. */
      changeClient() {
        for (const listener of clientListeners) listener();
      },
      onClientChange(listener: () => void) {
        clientListeners.add(listener);
        return () => clientListeners.delete(listener);
      },
      setStatus(next: string) {
        status = next;
        for (const listener of listeners) listener();
      },
      getState: () => ({ connection: { status } }),
      subscribe(listener: () => void) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
});

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: (listener: () => void) => app.onClientChange(listener),
  store: app,
}));

import {
  catalogKey,
  getModelState,
  listProgress,
  loadModels,
  modelsFor,
  refreshModels,
  resetModelStoreForTests,
  STUCK_REREAD_MS,
  startModelWatch,
} from "./modelStore";

function catalog(overrides: Partial<HarnessModelCatalog> = {}): HarnessModelCatalog {
  return {
    harness: "claude_code",
    status: "ready",
    models: [
      { id: "default", display_name: "Default", description: null, is_default: true, efforts: [] },
      { id: "model-a", display_name: "Model A", description: null, is_default: false, efforts: [] },
    ],
    source: { kind: "harness" },
    fetched_at: "2026-11-28T00:00:00.000Z",
    error: null,
    refreshing: false,
    revision: 10,
    ...overrides,
  };
}

describe("harness model store", () => {
  beforeEach(() => {
    request.mockReset();
    app.setStatus("connecting");
    resetModelStoreForTests();
  });

  it("asks for every catalogue as soon as the connection comes online", async () => {
    request.mockResolvedValue({ type: "harness_models", catalogs: [catalog()] });
    startModelWatch();
    expect(request).not.toHaveBeenCalled();

    app.setStatus("online");
    expect(request).toHaveBeenCalledWith({
      type: "list_harness_models",
      host: null,
      refresh: false,
      harness: null,
    });
    await vi.waitFor(() => expect(getModelState().loaded).toBe(true));
    expect(modelsFor("claude_code").map((model) => model.id)).toEqual(["default", "model-a"]);
    expect(modelsFor("codex")).toEqual([]);

    // Staying online does not ask again; a reconnect does.
    app.setStatus("online");
    expect(request).toHaveBeenCalledTimes(1);
    app.setStatus("reconnecting");
    app.setStatus("online");
    expect(request).toHaveBeenCalledTimes(2);
  });

  it("reads again when another computer comes to the front already online", async () => {
    request.mockResolvedValue({ type: "harness_models", catalogs: [catalog()] });
    app.setStatus("online");
    startModelWatch();
    await vi.waitFor(() => expect(getModelState().loaded).toBe(true));
    request.mockResolvedValue({
      type: "harness_models",
      catalogs: [catalog({ harness: "codex", revision: 1 })],
    });
    // ADR-115: the front changes with no offline step in between.
    app.changeClient();
    expect(request).toHaveBeenCalledTimes(2);
    // The other computer's lists replace the last one's, whatever their
    // revisions.
    await vi.waitFor(() => expect(getModelState().catalogs.codex).toBeDefined());
    expect(getModelState().catalogs.claude_code).toBeUndefined();
  });

  it("calls a list settled only once this connection's detection is over", async () => {
    request.mockResolvedValue({
      type: "harness_models",
      catalogs: [catalog({ refreshing: true })],
    });
    app.setStatus("online");
    startModelWatch();
    expect(listProgress("claude_code")).toBe("waiting");
    await vi.waitFor(() => expect(getModelState().loaded).toBe(true));
    // A saved list that is being read again may still gain a model.
    expect(listProgress("claude_code")).toBe("detecting");
    // The daemon's answer left this one out: it is not coming.
    expect(listProgress("codex")).toBe("absent");
    emitHarnessModelsFrame(SOURCE, catalog({ revision: 11 }));
    expect(listProgress("claude_code")).toBe("settled");

    // Another computer comes to the front: the lists held are the last one's.
    request.mockRejectedValue(new Error("offline"));
    app.changeClient();
    expect(getModelState().loaded).toBe(true);
    expect(listProgress("claude_code")).toBe("waiting");
    expect(listProgress("codex")).toBe("waiting");
    // A read that failed is an end too, never an endless wait.
    await vi.waitFor(() => expect(getModelState().error).not.toBeNull());
    // The previous computer's catalogue is still cached but cannot fill this link.
    expect(getModelState().catalogs.claude_code).toBeDefined();
    expect(listProgress("claude_code")).toBe("absent");
  });

  it("follows catalogue events from the daemon", () => {
    startModelWatch();
    emitHarnessModelsFrame(SOURCE, catalog({ harness: "codex", status: "detecting", models: [] }));
    expect(getModelState().catalogs.codex?.status).toBe("detecting");
    emitHarnessModelsFrame(
      SOURCE,
      catalog({
        harness: "codex",
        models: [
          { id: "model-c", display_name: null, description: null, is_default: false, efforts: [] },
        ],
        revision: 11,
      }),
    );
    expect(modelsFor("codex").map((model) => model.id)).toEqual(["model-c"]);
  });

  it("refreshes one harness on request", async () => {
    request.mockResolvedValue({
      type: "harness_models",
      catalogs: [catalog({ refreshing: true })],
    });
    await refreshModels("claude_code");
    expect(request).toHaveBeenCalledWith({
      type: "list_harness_models",
      host: null,
      refresh: true,
      harness: "claude_code",
    });
    expect(getModelState().catalogs.claude_code?.refreshing).toBe(true);
  });

  it("refreshes only one configured agent from its picker", async () => {
    request.mockResolvedValue({ type: "harness_models", catalogs: [] });
    await refreshModels("acp", "my-agent");
    expect(request).toHaveBeenCalledWith({
      type: "list_harness_models",
      host: null,
      refresh: true,
      harness: "acp",
      agent_id: "my-agent",
    });
  });

  it("keeps what it has when the daemon cannot answer", async () => {
    resetModelStoreForTests({ catalogs: { claude_code: catalog() } });
    request.mockRejectedValue(new Error("unknown request"));
    await loadModels();
    expect(getModelState().error?.message).toContain("unknown request");
    expect(modelsFor("claude_code")).toHaveLength(2);
  });

  it("never invents a model", () => {
    expect(modelsFor("antigravity")).toEqual([]);
  });

  it("never lets an older reply overwrite a newer event", async () => {
    startModelWatch();
    // The refresh reply is built before detection settles but arrives last.
    let answer: (value: unknown) => void = () => {};
    request.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    const pending = refreshModels("claude_code");
    emitHarnessModelsFrame(
      SOURCE,
      catalog({ models: [], status: "error", error: "x", revision: 12 }),
    );
    emitHarnessModelsFrame(SOURCE, catalog({ revision: 13 }));
    answer({
      type: "harness_models",
      catalogs: [catalog({ refreshing: true, revision: 11 })],
    });
    await pending;
    const kept = getModelState().catalogs.claude_code;
    expect(kept?.revision).toBe(13);
    expect(kept?.refreshing).toBe(false);
    expect(modelsFor("claude_code")).toHaveLength(2);

    // An older event is ignored as well; an equal or newer one applies.
    emitHarnessModelsFrame(SOURCE, catalog({ models: [], revision: 12 }));
    expect(modelsFor("claude_code")).toHaveLength(2);
    emitHarnessModelsFrame(SOURCE, catalog({ models: [], revision: 14 }));
    expect(modelsFor("claude_code")).toHaveLength(0);
  });

  it("takes a new daemon's lists even when its revisions restart lower", async () => {
    startModelWatch();
    request.mockResolvedValue({
      type: "harness_models",
      catalogs: [catalog({ revision: 1_000 }), catalog({ harness: "codex", revision: 1_000 })],
    });
    app.setStatus("online");
    await vi.waitFor(() => expect(getModelState().catalogs.claude_code?.revision).toBe(1_000));

    // Another host (or a daemon whose clock went back) with lower revisions.
    app.setStatus("connecting");
    let answer: (value: unknown) => void = () => {};
    request.mockReturnValue(new Promise((resolve) => (answer = resolve)));
    app.setStatus("online");
    // Its events and its reply both count in the new connection.
    emitHarnessModelsFrame(SOURCE, catalog({ harness: "opencode", revision: 5 }));
    answer({
      type: "harness_models",
      catalogs: [
        catalog({
          models: [
            {
              id: "other-host",
              display_name: null,
              description: null,
              is_default: true,
              efforts: [],
            },
          ],
          revision: 3,
        }),
        catalog({ harness: "opencode", models: [], revision: 4 }),
      ],
    });
    await vi.waitFor(() =>
      expect(modelsFor("claude_code").map((model) => model.id)).toEqual(["other-host"]),
    );
    // A harness the new daemon does not report is dropped, and the reply
    // did not overwrite the newer event from the same connection.
    expect(getModelState().catalogs.codex).toBeUndefined();
    expect(getModelState().catalogs.opencode?.revision).toBe(5);
    expect(modelsFor("opencode")).toHaveLength(2);

    // Within the connection the higher revision still wins.
    emitHarnessModelsFrame(SOURCE, catalog({ models: [], revision: 2 }));
    expect(modelsFor("claude_code").map((model) => model.id)).toEqual(["other-host"]);
    emitHarnessModelsFrame(SOURCE, catalog({ models: [], revision: 6 }));
    expect(modelsFor("claude_code")).toEqual([]);
  });

  it("drops a reply to a request sent on an earlier connection", async () => {
    startModelWatch();
    let first: (value: unknown) => void = () => {};
    request.mockReturnValueOnce(new Promise((resolve) => (first = resolve)));
    app.setStatus("online");
    request.mockResolvedValueOnce({
      type: "harness_models",
      catalogs: [catalog({ revision: 2 })],
    });
    app.setStatus("reconnecting");
    app.setStatus("online");
    await vi.waitFor(() => expect(getModelState().catalogs.claude_code?.revision).toBe(2));
    first({
      type: "harness_models",
      catalogs: [catalog({ models: [], revision: 9 })],
    });
    await Promise.resolve();
    await Promise.resolve();
    expect(getModelState().catalogs.claude_code?.revision).toBe(2);
  });

  it("re-reads once when a catalogue is still detecting after the probe deadline", async () => {
    vi.useFakeTimers();
    try {
      request.mockResolvedValue({
        type: "harness_models",
        catalogs: [catalog({ status: "detecting", models: [], refreshing: true })],
      });
      await loadModels();
      expect(request).toHaveBeenCalledTimes(1);

      await vi.advanceTimersByTimeAsync(STUCK_REREAD_MS - 1);
      expect(request).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(request).toHaveBeenCalledTimes(2);
      expect(request).toHaveBeenLastCalledWith({
        type: "list_harness_models",
        host: null,
        refresh: false,
        harness: null,
      });

      // Still stuck: the re-read does not turn into polling.
      await vi.advanceTimersByTimeAsync(STUCK_REREAD_MS * 3);
      expect(request).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not re-read when detection settles in time", async () => {
    vi.useFakeTimers();
    try {
      startModelWatch();
      emitHarnessModelsFrame(
        SOURCE,
        catalog({ status: "detecting", models: [], refreshing: true }),
      );
      emitHarnessModelsFrame(SOURCE, catalog({ revision: 11 }));
      await vi.advanceTimersByTimeAsync(STUCK_REREAD_MS * 2);
      expect(request).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps one list per configured agent, apart from each other", async () => {
    startModelWatch();
    request.mockResolvedValue({
      type: "harness_models",
      catalogs: [
        catalog({ harness: "acp", agent_id: "agent-a", models: [] }),
        catalog({ harness: "acp", agent_id: "agent-b" }),
      ],
    });
    await loadModels();
    expect(catalogKey("acp", "agent-b")).toBe("acp:agent-b");
    expect(modelsFor("acp", "agent-a")).toEqual([]);
    expect(modelsFor("acp", "agent-b").map((model) => model.id)).toEqual(["default", "model-a"]);
    // An agent's event never lands on another agent's list.
    emitHarnessModelsFrame(SOURCE, catalog({ harness: "acp", agent_id: "agent-a", revision: 11 }));
    expect(modelsFor("acp", "agent-a")).toHaveLength(2);
    expect(getModelState().catalogs["acp:agent-b"]?.revision).toBe(10);
  });
});
