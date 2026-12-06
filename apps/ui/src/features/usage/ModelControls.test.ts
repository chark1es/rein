import { beforeEach, describe, expect, it, vi } from "vitest";

/** Two machines' clients; switching machines replaces the one in use. */
const clients = vi.hoisted(() => {
  const answer = (machine: string) =>
    vi.fn(async (body: { type: string; changes?: Record<string, boolean | string | null> }) => ({
      type: "usage_prices",
      prices: {
        overrides: {},
        models: [],
        editable: true,
        hidden:
          body.type === "set_hidden_usage_models"
            ? Object.entries(body.changes ?? {})
                .filter(([, hidden]) => hidden === true)
                .map(([model]) => model)
            : [],
        // A merge answer keeps exactly the models it was told to merge.
        merged:
          body.type === "set_usage_model_merges"
            ? Object.fromEntries(
                Object.entries(body.changes ?? {}).filter(([, row]) => typeof row === "string"),
              )
            : {},
        machine,
      },
    }));
  const a = { request: answer("a"), onReady: () => () => undefined };
  const b = { request: answer("b"), onReady: () => () => undefined };
  return {
    a,
    b,
    current: a as typeof a,
    changed: null as ((client: unknown) => void) | null,
  };
});

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => clients.current,
  onClientChange: (listener: (client: unknown) => void) => {
    clients.changed = listener;
    return () => undefined;
  },
  getState: () => ({ ui: { selectedThreadId: null, route: { kind: "usage" } }, threads: {} }),
  applyResumeSchedule: vi.fn(),
  applyLimitObservation: vi.fn(),
  onAppEvent: () => () => undefined,
}));

vi.mock("@/lib/client/frames", () => ({
  onUsageFrame: () => () => undefined,
  onAccountLimitsFrame: () => () => undefined,
  onProxyFrame: () => () => undefined,
}));

const toasts = vi.hoisted(() => ({
  pushed: [] as Array<{ title: string; action?: { onClick: () => void } }>,
  dismissed: [] as unknown[],
}));
vi.mock("@/lib/toast", () => ({
  pushToast: (input: { title: string; action?: { onClick: () => void } }) => {
    toasts.pushed.push(input);
    return `toast-${toasts.pushed.length}`;
  },
  dismissToast: (id: unknown) => {
    toasts.dismissed.push(id);
  },
}));

const { changeMerges, hideModels, removeFromRow, unmergeRow } = await import("./ModelControls");
const {
  loadPrices,
  resetUsageStoreForTests,
  setModelsHidden,
  startUsageWatch,
  usageClientGeneration,
} = await import("./usageStore");

startUsageWatch();

/** Switches machines, as a sign-in or a host switch does. */
function switchTo(client: typeof clients.a) {
  clients.current = client;
  clients.changed?.(client);
}

beforeEach(() => {
  resetUsageStoreForTests();
  clients.current = clients.a;
  clients.a.request.mockClear();
  clients.b.request.mockClear();
  toasts.pushed = [];
  toasts.dismissed = [];
});

const sent = (client: typeof clients.a) =>
  client.request.mock.calls
    .map(([body]) => body)
    .filter((body) => body.type !== "get_usage" && body.type !== "get_usage_prices");

describe("Undo for a hidden model", () => {
  it("shows the model again on the machine it was hidden on", async () => {
    await hideModels(["team/model-x"], true);
    expect(toasts.pushed).toHaveLength(1);
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(sent(clients.a)).toContainEqual({
        type: "set_hidden_usage_models",
        changes: { "team/model-x": false },
      }),
    );
  });

  it("goes away with its machine, and never changes the one switched to", async () => {
    await hideModels(["team/model-x"], true);
    switchTo(clients.b);
    // The toast offering Undo is dismissed when its machine is left behind.
    expect(toasts.dismissed).toEqual(["toast-1"]);
    // Even an Undo clicked as the toast leaves sends nothing to machine B.
    toasts.pushed[0]?.action?.onClick();
    await Promise.resolve();
    await Promise.resolve();
    expect(sent(clients.b)).toEqual([]);
    expect(sent(clients.a)).toEqual([
      { type: "set_hidden_usage_models", changes: { "team/model-x": true } },
    ]);
  });

  it("sends nothing for a change bound to a client that was replaced", async () => {
    const generation = usageClientGeneration();
    switchTo(clients.b);
    const result = await setModelsHidden({ "team/model-x": false }, { generation });
    expect(result).toEqual({ ok: false, error: null });
    expect(sent(clients.b)).toEqual([]);
  });
});

describe("Undo for a merge", () => {
  it("puts the models back on the machine they were merged on", async () => {
    await changeMerges({ a: "Opus", b: "Opus" }, "Merged into Opus");
    expect(toasts.pushed.map((toast) => toast.title)).toEqual(["Merged into Opus"]);
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(sent(clients.a)).toContainEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null },
      }),
    );
    // Undo says nothing more; the rows simply come back.
    expect(toasts.pushed).toHaveLength(1);
  });

  it("goes away with its machine, and never changes the one switched to", async () => {
    await changeMerges({ a: "Opus", b: "Opus" }, "Merged into Opus");
    switchTo(clients.b);
    expect(toasts.dismissed).toEqual(["toast-1"]);
    toasts.pushed[0]?.action?.onClick();
    await Promise.resolve();
    await Promise.resolve();
    expect(sent(clients.b)).toEqual([]);
  });

  it("toasts a refusal unless the dialog shows it itself", async () => {
    clients.a.request.mockRejectedValueOnce(new Error("refused"));
    const toasted = await changeMerges({ a: "x", b: "x" }, "Merged into x");
    expect(toasted.ok).toBe(false);
    expect(toasts.pushed.map((toast) => toast.title)).toEqual(["Couldn't change the merged rows"]);
    clients.a.request.mockRejectedValueOnce(new Error("refused"));
    const inline = await changeMerges({ a: "x", b: "x" }, "Merged into x", { inline: true });
    expect(inline.ok).toBe(false);
    expect(toasts.pushed).toHaveLength(1);
  });
});

describe("taking models out of a merged row", () => {
  const lastChange = () => sent(clients.a).at(-1);

  it("takes the whole row apart on Unmerge", async () => {
    clients.a.request.mockResolvedValueOnce({
      type: "usage_prices",
      prices: {
        overrides: {},
        models: [],
        editable: true,
        hidden: [],
        merged: { a: "Opus", b: "Opus", c: "Opus" },
        machine: "a",
      },
    });
    await loadPrices();
    unmergeRow("Opus", ["a", "b", "c"]);
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null, c: null },
      }),
    );
    await vi.waitFor(() =>
      expect(toasts.pushed.map((toast) => toast.title)).toEqual(["Opus unmerged"]),
    );
  });

  it("takes one model out and keeps the rest together", async () => {
    removeFromRow("Opus", ["a", "b", "c"], "b");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({ type: "set_usage_model_merges", changes: { b: null } }),
    );
  });

  it("renames a row whose namesake leaves, so the daemon does not put it back", async () => {
    removeFromRow("a", ["a", "b", "c"], "a");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: "b", c: "b" },
      }),
    );
  });

  it("takes a row of two apart when one leaves", async () => {
    removeFromRow("a", ["a", "b"], "a");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null },
      }),
    );
  });
});
