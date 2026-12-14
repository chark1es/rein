import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

beforeAll(async () => {
  await ensureNamespaces(["usage"]);
});

/** Two machines' clients; switching machines replaces the one in use. */
const clients = vi.hoisted(() => {
  /** Each machine's saved merges, as its daemon keeps them. */
  const saved: Record<string, Record<string, string>> = { a: {}, b: {} };
  const answer = (machine: string) =>
    vi.fn(
      async (body: {
        type: string;
        changes?: Record<string, boolean | string | null>;
      }): Promise<Record<string, unknown>> => {
        const prices = {
          overrides: {},
          models: [],
          editable: true,
          hidden:
            body.type === "set_hidden_usage_models"
              ? Object.entries(body.changes ?? {})
                  .filter(([, hidden]) => hidden === true)
                  .map(([model]) => model)
              : [],
          merged: saved[machine] ?? {},
          machine,
        };
        if (body.type !== "set_usage_model_merges") return { type: "usage_prices", prices };
        // A merge answer says what changed, model by model, like the daemon.
        // Maps, so a model named "__proto__" is a key like any other.
        const before = new Map(Object.entries(saved[machine] ?? {}));
        const after = new Map(before);
        for (const [model, row] of Object.entries(body.changes ?? {})) {
          if (typeof row === "string") after.set(model, row);
          else after.delete(model);
        }
        saved[machine] = Object.fromEntries(after);
        const changed = Object.fromEntries(
          [...new Set([...before.keys(), ...after.keys()])].flatMap((model) =>
            before.get(model) === after.get(model)
              ? []
              : [[model, { before: before.get(model) ?? null, after: after.get(model) ?? null }]],
          ),
        );
        return {
          type: "usage_model_merges",
          prices: { ...prices, merged: Object.fromEntries(after) },
          changed,
        };
      },
    );
  const a = { request: answer("a"), onReady: () => () => undefined };
  const b = { request: answer("b"), onReady: () => () => undefined };
  return {
    a,
    b,
    saved,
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
const { ReinRequestError } = await import("@/lib/client/errors");
const { resetUsageStoreForTests, setModelsHidden, startUsageWatch, usageClientGeneration } =
  await import("./usageStore");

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
  clients.saved.a = {};
  clients.saved.b = {};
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

  it("shows again only what this hide hid, as the daemon said", async () => {
    // Another device had already hidden team/model-a.
    clients.a.request.mockResolvedValueOnce({
      type: "usage_prices",
      prices: { overrides: {}, models: [], editable: true, hidden: ["a", "b"] },
      changed: ["b"],
    });
    await hideModels(["a", "b"], true, { label: "Opus" });
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(sent(clients.a).at(-1)).toEqual({
        type: "set_hidden_usage_models",
        changes: { b: false },
      }),
    );
  });

  it("undoes on condition the hide is still the last word on its models", async () => {
    clients.a.request.mockResolvedValueOnce({
      type: "usage_prices",
      prices: { overrides: {}, models: [], editable: true, hidden: ["a"] },
      changed: ["a"],
      mark: "hide_1",
    });
    await hideModels(["a"], true);
    // Another device showed or hid `a` again since: the daemon refuses.
    clients.a.request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "a was shown or hidden again since it was hidden; nothing was changed",
        hint: null,
      }),
    );
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(sent(clients.a)).toContainEqual({
        type: "set_hidden_usage_models",
        changes: { a: false },
        hidden_by: "hide_1",
      }),
    );
    await vi.waitFor(() =>
      expect(toasts.pushed.at(-1)).toMatchObject({
        title: "Couldn't undo the hide",
        description: "It was shown or hidden again since, so nothing was undone.",
      }),
    );
    // The settings are read again, so the page shows what is there.
    await vi.waitFor(() =>
      expect(clients.a.request.mock.calls.some(([body]) => body.type === "get_usage_prices")).toBe(
        true,
      ),
    );
  });

  it("hides a merged row only while it holds what was seen", async () => {
    clients.a.request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "the row Opus changed since it was shown; nothing was changed",
        hint: null,
      }),
    );
    await hideModels(["a", "b"], true, { label: "Opus", seenRows: { Opus: ["a", "b"] } });
    expect(sent(clients.a)[0]).toEqual({
      type: "set_hidden_usage_models",
      changes: { a: true, b: true },
      seen_rows: { Opus: ["a", "b"] },
    });
    expect(toasts.pushed).toEqual([
      expect.objectContaining({
        title: "Couldn't hide the model",
        description: "This row changed since it was shown; check it and try again.",
      }),
    ]);
  });

  it("offers no Undo when the hide hid nothing new", async () => {
    clients.a.request.mockResolvedValueOnce({
      type: "usage_prices",
      prices: { overrides: {}, models: [], editable: true, hidden: ["a"] },
      changed: [],
    });
    await hideModels(["a"], true);
    expect(toasts.pushed).toEqual([]);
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
    // Exactly what the merge did, on condition nothing moved them since.
    await vi.waitFor(() =>
      expect(sent(clients.a)).toContainEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null },
        seen_rows: { Opus: ["a", "b"] },
      }),
    );
    // Undo says nothing more; the rows simply come back.
    expect(toasts.pushed).toHaveLength(1);
  });

  it("undoes only what it did, leaving a row another device made meanwhile", async () => {
    // Another device already keeps c and d together on this machine.
    clients.saved.a = { c: "C", d: "C" };
    await changeMerges({ a: "Opus", b: "Opus" }, "Merged into Opus");
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(sent(clients.a).at(-1)).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null },
        seen_rows: { Opus: ["a", "b"] },
      }),
    );
    expect(clients.saved.a).toEqual({ c: "C", d: "C" });
  });

  it("says when its models moved since and nothing was undone", async () => {
    await changeMerges({ a: "Opus", b: "Opus" }, "Merged into Opus");
    clients.a.request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "the row Opus changed since it was shown; nothing was changed",
        hint: null,
      }),
    );
    toasts.pushed[0]?.action?.onClick();
    await vi.waitFor(() =>
      expect(toasts.pushed.map((toast) => toast.title)).toContain("Couldn't undo the change"),
    );
    expect(toasts.pushed.at(-1)).toMatchObject({
      description: "This row changed since it was shown; check it and try again.",
    });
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
    clients.saved.a = { a: "Opus", b: "Opus", c: "Opus" };
    unmergeRow("Opus", ["a", "b", "c"]);
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null, c: null },
        seen_rows: { Opus: ["a", "b", "c"] },
      }),
    );
    await vi.waitFor(() =>
      expect(toasts.pushed.map((toast) => toast.title)).toEqual(["Opus unmerged"]),
    );
  });

  it("sends nothing from rows read through a machine that was left", async () => {
    const generation = usageClientGeneration();
    switchTo(clients.b);
    unmergeRow("Opus", ["a", "b"], generation);
    removeFromRow("Opus", ["a", "b", "c"], "a", generation);
    await Promise.resolve();
    await Promise.resolve();
    expect(sent(clients.b)).toEqual([]);
    expect(sent(clients.a)).toEqual([]);
  });

  it("takes one model out and keeps the rest together", async () => {
    removeFromRow("Opus", ["a", "b", "c"], "b");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { b: null },
        seen_rows: { Opus: ["a", "b", "c"] },
      }),
    );
  });

  it("renames a row whose namesake leaves, so the daemon does not put it back", async () => {
    removeFromRow("a", ["a", "b", "c"], "a");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: "b", c: "b" },
        seen_rows: { a: ["a", "b", "c"], b: [] },
      }),
    );
  });

  it("takes a row of two apart when one leaves", async () => {
    removeFromRow("a", ["a", "b"], "a");
    await vi.waitFor(() =>
      expect(lastChange()).toEqual({
        type: "set_usage_model_merges",
        changes: { a: null, b: null },
        seen_rows: { a: ["a", "b"] },
      }),
    );
  });
});
