// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { UsagePrices, UsageReport, UsageTotals } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" as string },
    ui: { selectedThreadId: null as string | null },
    threads: {} as Record<string, unknown>,
  },
  responses: {} as Record<string, unknown>,
  failing: new Set<string>(),
  /** Requests refused because a row changed on another device. */
  conflicting: new Set<string>(),
  requests: [] as Array<{ type: string; [key: string]: unknown }>,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  getClient: () => ({
    request: async (body: { type: string; [key: string]: unknown }) => {
      mock.requests.push(body);
      if (mock.failing.has(body.type)) throw new Error("opus is already merged into Opus");
      if (mock.conflicting.has(body.type)) {
        const { ReinRequestError } = await import("@/lib/client/errors");
        throw new ReinRequestError({
          code: "conflict",
          message: "the row changed since it was shown; nothing was changed",
          hint: null,
        });
      }
      return mock.responses[body.type];
    },
  }),
  navigate: vi.fn(),
  applyResumeSchedule: vi.fn(),
  applyLimitObservation: vi.fn(),
}));

vi.mock("@/lib/client/frames", () => ({ onUsageFrame: () => () => undefined }));

const toasts = vi.hoisted(() => ({
  pushed: [] as Array<{ title: string; action?: { onClick: () => void } }>,
}));
vi.mock("@/lib/toast", () => ({
  pushToast: (input: { title: string; action?: { onClick: () => void } }) => {
    toasts.pushed.push(input);
    return "t";
  },
  dismissToast: () => undefined,
}));

const { UsagePage } = await import("./UsagePage");
const { loadUsage, resetUsageStoreForTests, setGroupBy } = await import("./usageStore");

function totals(overrides: Partial<UsageTotals> = {}): UsageTotals {
  return {
    input_tokens: 9_000,
    output_tokens: 3_400,
    cached_input_tokens: 0,
    cached_creation_tokens: 0,
    cost_micros: 1_250_000,
    ttft_ms: 640,
    tps: 42,
    wall_ms: 200_000,
    generation_ms: 100_000,
    active_ms: 125_000,
    idle_ms: 125_000,
    runtime_ms: 250_000,
    turns: 3,
    ...overrides,
  };
}

const OPUS = "claude-opus-5-5";
const PROXY = "cliproxy/claude-opus-5-5";
const GO = "opencode-go/claude-opus-5-5";
const merged = { [OPUS]: OPUS, [PROXY]: OPUS };

const point = { start: "2026-03-09T00:00:00Z", end: "2026-03-10T00:00:00Z", totals: totals() };

/** The daemon's merged report: Opus and its proxy id as one row. */
const report = {
  scope: "global",
  scope_id: null,
  range: { since: null, until: null },
  group_by: "model",
  bucket: "day",
  series_group_by: "model",
  totals: totals(),
  buckets: [point],
  series: [
    { key: OPUS, points: [point] },
    { key: GO, points: [point] },
    { key: "gpt-6", points: [point] },
  ],
  groups: [
    { key: OPUS, totals: totals({ cost_micros: 3_000_000 }) },
    { key: GO, totals: totals({ cost_micros: 20 }) },
    { key: "gpt-6", totals: totals({ cost_micros: 10 }) },
  ],
  merged,
} as UsageReport;

const prices: UsagePrices = {
  overrides: {
    [PROXY]: {
      input_per_million: 1_000_000,
      output_per_million: 2_000_000,
      cache_read_per_million: null,
      cache_write_per_million: null,
    },
  },
  models: [OPUS, PROXY, GO, "gpt-6"].sort().map((model) => ({ model, builtin: null })),
  editable: true,
  hidden: [],
  merged,
};

beforeAll(async () => {
  await ensureNamespaces(["usage", "thread"]);
  installPopupStubs();
});

beforeEach(() => {
  mock.app.connection.status = "online";
  mock.failing.clear();
  mock.conflicting.clear();
  mock.requests = [];
  toasts.pushed = [];
  mock.responses = {
    get_usage: { type: "usage_report", report },
    get_usage_prices: { type: "usage_prices", prices },
    set_usage_model_merges: {
      type: "usage_model_merges",
      prices: { ...prices, merged: {} },
      changed: {
        [OPUS]: { before: OPUS, after: null },
        [PROXY]: { before: OPUS, after: null },
      },
    },
    set_hidden_usage_models: { type: "usage_prices", prices: { ...prices, hidden: [OPUS, PROXY] } },
  };
  resetUsageStoreForTests();
  setGroupBy("model");
});

afterEach(cleanup);

function openMenu(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
}

const rowNames = () =>
  [...document.querySelectorAll(".q-usage-tbl tbody .q-usage-key")].map((node) => node.textContent);

/** The series the legend names, without their totals. */
const legendKeys = () =>
  [...document.querySelectorAll(".q-legend > span")]
    .map((node) => node.textContent?.split(" ")[0] ?? "")
    .sort();

const merges = () => mock.requests.filter((body) => body.type === "set_usage_model_merges");

async function pick(name: string) {
  await act(async () => {
    fireEvent.click(await screen.findByRole("menuitem", { name }));
  });
}

describe("a merged row", () => {
  it("is named once, says how many models it holds and lists them", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    expect(rowNames()).toEqual([OPUS, "gpt-6", GO]);
    const count = screen.getByText("2 models", { exact: false });
    expect(count.getAttribute("title")).toBe(`${OPUS}, ${PROXY}`);
    // A member's custom price marks the row.
    expect(screen.getAllByText("custom price")).toHaveLength(1);
    // The page asks the daemon to merge the report it shows.
    expect(mock.requests).toContainEqual(
      expect.objectContaining({ type: "get_usage", merge_models: true }),
    );
  });

  it("opens the price editor on every model from its cost", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    fireEvent.click(screen.getByRole("button", { name: `Prices for the models in ${OPUS}` }));
    const dialog = await screen.findByRole("dialog", { name: "Model prices" });
    // Opened unfiltered: no new row typed in for the merged row's name.
    expect(within(dialog).queryByDisplayValue(OPUS)).toBeNull();
  });

  it("unmerges with Undo", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Unmerge");
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [OPUS]: null, [PROXY]: null },
        seen_rows: { [OPUS]: [OPUS, PROXY] },
      },
    ]);
    // The report is read again: the daemon merges it.
    expect(mock.requests.filter((body) => body.type === "get_usage").length).toBeGreaterThan(1);
    const toast = toasts.pushed.find((entry) => entry.title === `${OPUS} unmerged`);
    expect(toast?.action).toBeTruthy();
    mock.responses.set_usage_model_merges = { type: "usage_model_merges", prices, changed: {} };
    await act(async () => toast?.action?.onClick());
    // Exactly what Unmerge did, while the models are still on their own.
    expect(merges().at(-1)).toEqual({
      type: "set_usage_model_merges",
      changes: { [OPUS]: OPUS, [PROXY]: OPUS },
      seen_rows: { [OPUS]: [] },
    });
  });

  it("renames every member at once", async () => {
    mock.responses.set_usage_model_merges = {
      type: "usage_model_merges",
      prices: { ...prices, merged: { [OPUS]: "Opus 5.5", [PROXY]: "Opus 5.5" } },
      changed: {
        [OPUS]: { before: OPUS, after: "Opus 5.5" },
        [PROXY]: { before: OPUS, after: "Opus 5.5" },
      },
    };
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Rename…");
    const dialog = await screen.findByRole("dialog", { name: "Rename row" });
    const name = within(dialog).getByLabelText("Name");
    const save = within(dialog).getByRole("button", { name: "Save" });
    // The same name changes nothing.
    expect(save.hasAttribute("disabled")).toBe(true);
    fireEvent.change(name, { target: { value: " Opus 5.5 " } });
    await act(async () => fireEvent.click(save));
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [OPUS]: "Opus 5.5", [PROXY]: "Opus 5.5" },
        seen_rows: { [OPUS]: [OPUS, PROXY], "Opus 5.5": [] },
      },
    ]);
    expect(screen.queryByRole("dialog", { name: "Rename row" })).toBeNull();
    // Undo puts the old name back, on condition the renamed row still holds
    // what the rename left in it.
    const toast = toasts.pushed.find((entry) => entry.title === "Renamed to Opus 5.5");
    expect(toast?.action).toBeDefined();
    await act(async () => toast?.action?.onClick());
    expect(merges().at(-1)).toEqual({
      type: "set_usage_model_merges",
      changes: { [OPUS]: OPUS, [PROXY]: OPUS },
      seen_rows: { [OPUS]: [], "Opus 5.5": [OPUS, PROXY] },
    });
  });

  it("takes one model out from its own actions", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    const member = await screen.findByRole("menuitem", {
      name: `Actions for ${PROXY} in this row`,
    });
    openMenu(member);
    // Prices stay per model: the member's own price is offered.
    expect(await screen.findByRole("menuitem", { name: "Edit custom price…" })).toBeTruthy();
    await pick(`Remove ${PROXY} from this row`);
    // A row of two is taken apart when one leaves.
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [PROXY]: null, [OPUS]: null },
        seen_rows: { [OPUS]: [OPUS, PROXY] },
      },
    ]);
  });

  it("hides every member at once, with one Undo", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Hide from usage");
    expect(mock.requests).toContainEqual({
      type: "set_hidden_usage_models",
      changes: { [OPUS]: true, [PROXY]: true },
      // The row as it was seen: a member added since makes it hide nothing.
      seen_rows: { [OPUS]: [OPUS, PROXY].sort() },
    });
    expect(rowNames()).toEqual(["gpt-6", GO]);
    expect(toasts.pushed.map((toast) => toast.title)).toContain(`${OPUS} hidden`);
    expect(legendKeys()).toEqual(["gpt-6", GO].sort());
  });

  it("hides every member it shows, and Undo shows only what the daemon says it hid", async () => {
    // This page last read the proxy id as hidden, a list that may be stale
    // (another device may have shown it), so the hide names it too. Here the
    // daemon says it was still hidden, so Undo leaves it hidden.
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, hidden: [PROXY] },
    };
    mock.responses.set_hidden_usage_models = {
      type: "usage_prices",
      prices: { ...prices, hidden: [OPUS, PROXY] },
      changed: [OPUS],
      mark: "hide_7",
    };
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Hide from usage");
    expect(mock.requests).toContainEqual({
      type: "set_hidden_usage_models",
      changes: { [OPUS]: true, [PROXY]: true },
      // The row as it was seen: a member added since makes it hide nothing.
      seen_rows: { [OPUS]: [OPUS, PROXY].sort() },
    });
    const toast = toasts.pushed.find((entry) => entry.title === `${OPUS} hidden`);
    mock.responses.set_hidden_usage_models = {
      type: "usage_prices",
      prices: { ...prices, hidden: [PROXY] },
    };
    await act(async () => toast?.action?.onClick());
    expect(mock.requests.filter((body) => body.type === "set_hidden_usage_models").at(-1)).toEqual({
      type: "set_hidden_usage_models",
      changes: { [OPUS]: false },
      hidden_by: "hide_7",
    });
  });

  it("shows again only what the daemon says this hide hid", async () => {
    // Another device hid the Opus id; this page has not heard yet.
    mock.responses.set_hidden_usage_models = {
      type: "usage_prices",
      prices: { ...prices, hidden: [OPUS, PROXY] },
      changed: [PROXY],
    };
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Hide from usage");
    const toast = toasts.pushed.find((entry) => entry.title === `${OPUS} hidden`);
    mock.responses.set_hidden_usage_models = {
      type: "usage_prices",
      prices: { ...prices, hidden: [OPUS] },
      changed: [PROXY],
    };
    await act(async () => toast?.action?.onClick());
    expect(mock.requests.filter((body) => body.type === "set_hidden_usage_models").at(-1)).toEqual({
      type: "set_hidden_usage_models",
      changes: { [PROXY]: false },
    });
  });

  it("will not rename a row onto another row's name", async () => {
    const both = { ...merged, [GO]: "Go", "gpt-6": "Go" };
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        groups: [report.groups[0], { key: "Go", totals: totals({ cost_micros: 30 }) }],
        merged: both,
      },
    };
    mock.responses.get_usage_prices = { type: "usage_prices", prices: { ...prices, merged: both } };
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Rename…");
    const dialog = await screen.findByRole("dialog", { name: "Rename row" });
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Go" } });
    expect(within(dialog).getByRole("button", { name: "Save" }).hasAttribute("disabled")).toBe(
      true,
    );
    expect(
      within(dialog).getByText("Another row is already called Go. Use Merge with… to join them."),
    ).toBeTruthy();
  });

  it("closes the rename when the row changes on another device while it is open", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick("Rename…");
    const dialog = await screen.findByRole("dialog", { name: "Rename row" });
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Opus 5.5" } });
    // Another device adds the opencode id to the row; the next report says so.
    mock.responses.get_usage = {
      type: "usage_report",
      report: { ...report, merged: { ...merged, [GO]: OPUS } },
    };
    await act(async () => loadUsage({ quiet: true }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Rename row" })).toBeNull());
    expect(toasts.pushed.map((toast) => toast.title)).toContain(
      "This row changed since it was shown; check it and try again.",
    );
    expect(merges()).toEqual([]);
  });

  it("stays while only some of its models are hidden", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, hidden: [PROXY] },
    };
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    expect(rowNames()).toEqual([OPUS, "gpt-6", GO]);
    expect(legendKeys()).toContain(OPUS);
  });
});

describe("the merge dialog", () => {
  async function openFrom(row: string) {
    render(<UsagePage />);
    await screen.findAllByText(row);
    openMenu(screen.getByRole("button", { name: `Actions for ${row}` }));
    await pick("Merge with…");
    return screen.findByRole("dialog", { name: "Merge models" });
  }

  it("merges the row with a row already merged, named after one of its ids", async () => {
    const after = { [OPUS]: OPUS, [PROXY]: OPUS, [GO]: OPUS };
    mock.responses.set_usage_model_merges = {
      type: "usage_model_merges",
      prices: { ...prices, merged: after },
      changed: { [GO]: { before: null, after: OPUS } },
    };
    const dialog = await openFrom(GO);
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    // Only the row it was opened from is ticked: one model is not a merge.
    expect(within(dialog).getByRole("checkbox", { name: GO }).getAttribute("aria-checked")).toBe(
      "true",
    );
    expect(merge.hasAttribute("disabled")).toBe(true);
    expect(within(dialog).getByText("Pick at least two models.")).toBeTruthy();
    // A merged row is one entry, not its members.
    expect(within(dialog).queryByRole("checkbox", { name: PROXY })).toBeNull();
    expect(within(dialog).getByLabelText("Name")).toHaveProperty("value", GO);

    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: OPUS } });
    await act(async () => fireEvent.click(merge));
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [OPUS]: OPUS, [PROXY]: OPUS, [GO]: OPUS },
        seen_rows: { [OPUS]: [OPUS, PROXY] },
      },
    ]);
    expect(screen.queryByRole("dialog", { name: "Merge models" })).toBeNull();
    const toast = toasts.pushed.find((entry) => entry.title === `Merged into ${OPUS}`);
    expect(toast?.action).toBeTruthy();
    // Undo puts the opencode id back on its own and leaves the old row.
    mock.responses.set_usage_model_merges = { type: "usage_model_merges", prices, changed: {} };
    await act(async () => toast?.action?.onClick());
    expect(merges().at(-1)).toEqual({
      type: "set_usage_model_merges",
      changes: { [GO]: null },
      seen_rows: { [OPUS]: [OPUS, PROXY, GO] },
    });
  });

  it("counts models, not entries: one merged row is already two", async () => {
    mock.responses.set_usage_model_merges = {
      type: "usage_model_merges",
      prices: { ...prices, merged: { [OPUS]: "Opus", [PROXY]: "Opus" } },
      changed: {},
    };
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: GO }));
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Opus" } });
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    expect(merge.hasAttribute("disabled")).toBe(false);
    await act(async () => fireEvent.click(merge));
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [OPUS]: "Opus", [PROXY]: "Opus" },
        seen_rows: { [OPUS]: [OPUS, PROXY], Opus: [] },
      },
    ]);
  });

  it("lists a row merged on another device once, as the rows on screen show it", async () => {
    // The prices were read before another device merged; the report is newer.
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, merged: {} },
    };
    const dialog = await openFrom(GO);
    expect(within(dialog).getByRole("checkbox", { name: OPUS })).toBeTruthy();
    expect(within(dialog).queryByRole("checkbox", { name: PROXY })).toBeNull();
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(3);
    // And the prices are read again, so the rest of the page catches up.
    expect(mock.requests.filter((body) => body.type === "get_usage_prices").length).toBeGreaterThan(
      1,
    );
  });

  it("unchecks a picked row that changed out of view, and never sends what was not seen", async () => {
    const dialog = await openFrom("gpt-6");
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    // Filter the picked row out of view.
    fireEvent.change(within(dialog).getByRole("searchbox", { name: "Filter models" }), {
      target: { value: "gpt" },
    });
    // Another device adds the opencode id to that row; a refresh lands.
    mock.responses.get_usage = {
      type: "usage_report",
      report: { ...report, merged: { ...merged, [GO]: OPUS } },
    };
    await act(async () => loadUsage({ quiet: true }));
    expect(within(dialog).getByRole("alert").textContent).toBe(`${OPUS} changed; check it again.`);
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    expect(merge.hasAttribute("disabled")).toBe(true);
    await act(async () => fireEvent.click(merge));
    expect(merges()).toEqual([]);
    fireEvent.change(within(dialog).getByRole("searchbox", { name: "Filter models" }), {
      target: { value: "" },
    });
    expect(within(dialog).getByRole("checkbox", { name: OPUS }).getAttribute("aria-checked")).toBe(
      "false",
    );
    // Checked again, it is the row as shown now.
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: OPUS } });
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { "gpt-6": OPUS, [OPUS]: OPUS, [PROXY]: OPUS, [GO]: OPUS },
        seen_rows: { [OPUS]: [OPUS, PROXY, GO] },
      },
    ]);
  });

  it("waits for an existing destination row to be checked, as it was seen", async () => {
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: "gpt-6" }));
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: OPUS } });
    fireEvent.change(within(dialog).getByRole("searchbox", { name: "Filter models" }), {
      target: { value: "gpt" },
    });
    // Another device adds a model to the destination row; a refresh lands.
    mock.responses.get_usage = {
      type: "usage_report",
      report: { ...report, merged: { ...merged, "team/d": OPUS } },
    };
    await act(async () => loadUsage({ quiet: true }));
    // The row was unchecked, so Merge would land among members never seen.
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    expect(merge.hasAttribute("disabled")).toBe(true);
    expect(within(dialog).getByText(`Check ${OPUS} to merge into it.`)).toBeTruthy();
    await act(async () => fireEvent.click(merge));
    expect(merges()).toEqual([]);
  });

  it("offers no Merge that moves nothing, from any row", async () => {
    const dialog = await openFrom(GO);
    // Unchecking the opening model leaves only an existing row, under its own name.
    fireEvent.click(within(dialog).getByRole("checkbox", { name: GO }));
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: OPUS } });
    expect(within(dialog).getByRole("button", { name: "Merge" }).hasAttribute("disabled")).toBe(
      true,
    );
    const hint = within(dialog).getByText(
      "Nothing to change: these models are already in that row.",
    );
    // The reason is announced politely and describes the button.
    const status = hint.closest('[role="status"]');
    expect(status?.getAttribute("aria-live")).toBe("polite");
    expect(
      within(dialog).getByRole("button", { name: "Merge" }).getAttribute("aria-describedby"),
    ).toBe(status?.id);
  });

  it("keeps a row and a model named __proto__ as keys like any other", async () => {
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        groups: [...report.groups, { key: "__proto__", totals: totals({ cost_micros: 1 }) }],
      },
    };
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, models: [...prices.models, { model: "__proto__", builtin: null }] },
    };
    const dialog = await openFrom("__proto__");
    fireEvent.click(within(dialog).getByRole("checkbox", { name: GO }));
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    const sent = merges()[0] as unknown as {
      changes: Record<string, unknown>;
      seen_rows: Record<string, unknown>;
    };
    expect(Object.hasOwn(sent.changes, "__proto__")).toBe(true);
    expect(Object.hasOwn(sent.seen_rows, "__proto__")).toBe(true);
    expect(JSON.parse(JSON.stringify(sent))).toEqual({
      type: "set_usage_model_merges",
      changes: { ["__proto__"]: "__proto__", [GO]: "__proto__" },
      seen_rows: { ["__proto__"]: [] },
    });
  });

  it("joins a model named like the row only if it ran", async () => {
    // X has a custom price but never ran: only picking it would add it.
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, models: [...prices.models, { model: "X", builtin: null }] },
    };
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: "gpt-6" }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "X" } });
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [GO]: "X", "gpt-6": "X" },
        seen_rows: { X: [] },
      },
    ]);
  });

  it("tells member lists apart entry by entry, newlines and all", async () => {
    const tricky = { ...merged, "a\nb": "X", c: "X" };
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        groups: [...report.groups, { key: "X", totals: totals({ cost_micros: 2 }) }],
        merged: tricky,
      },
    };
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, merged: tricky },
    };
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: "X" }));
    // Same text joined, different members: a, then "b\nc".
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        groups: [...report.groups, { key: "X", totals: totals({ cost_micros: 2 }) }],
        merged: { ...merged, a: "X", "b\nc": "X" },
      },
    };
    await act(async () => loadUsage({ quiet: true }));
    expect(within(dialog).getByRole("alert").textContent).toBe("X changed; check it again.");
  });

  it("keeps Merge off while the name points at a picked row that went away", async () => {
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: "gpt-6" }));
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: OPUS } });
    // Another device takes the row apart; a refresh lands.
    mock.responses.get_usage = { type: "usage_report", report: { ...report, merged: {} } };
    await act(async () => loadUsage({ quiet: true }));
    const alert = within(dialog).getByRole("alert");
    expect(alert.textContent).toBe(`${OPUS} changed; check it again.`);
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    expect(merge.hasAttribute("disabled")).toBe(true);
    expect(merge.getAttribute("aria-describedby")?.split(" ")).toContain(alert.id);
    // Touching another entry settles only that entry, not the row that went away.
    const gpt = within(dialog).getByRole("checkbox", { name: "gpt-6" });
    fireEvent.click(gpt);
    fireEvent.click(gpt);
    expect(merge.hasAttribute("disabled")).toBe(true);
    await act(async () => fireEvent.click(merge));
    expect(merges()).toEqual([]);
    // Another name is another merge, which may go ahead.
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Opus" } });
    expect(merge.hasAttribute("disabled")).toBe(false);
  });

  it("leaves a dialog opened again alone when an earlier, slow save answers", async () => {
    let answer: (value: unknown) => void = () => {};
    mock.responses.set_usage_model_merges = new Promise((resolve) => {
      answer = resolve;
    });
    const first = await openFrom(GO);
    fireEvent.click(within(first).getByRole("checkbox", { name: "gpt-6" }));
    await act(async () => fireEvent.click(within(first).getByRole("button", { name: "Merge" })));
    // Dismissed while it saves, then Merge with… on another row.
    await act(async () => fireEvent.keyDown(first, { key: "Escape" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Merge models" })).toBeNull());
    openMenu(screen.getByRole("button", { name: "Actions for gpt-6" }));
    await pick("Merge with…");
    const second = await screen.findByRole("dialog", { name: "Merge models" });
    fireEvent.change(within(second).getByLabelText("Name"), { target: { value: "Draft" } });
    await act(async () =>
      answer({
        type: "usage_model_merges",
        prices: { ...prices, merged: { ...merged, [GO]: GO, "gpt-6": GO } },
        changed: {
          [GO]: { before: null, after: GO },
          "gpt-6": { before: null, after: GO },
        },
      }),
    );
    // The first save's answer belongs to the first dialog; the draft stays.
    const still = screen.getByRole("dialog", { name: "Merge models" });
    expect((within(still).getByLabelText("Name") as HTMLInputElement).value).toBe("Draft");
  });

  it("offers no Merge that would change nothing", async () => {
    const dialog = await openFrom(OPUS);
    const merge = within(dialog).getByRole("button", { name: "Merge" });
    // The row alone, under its own name, is already what Merge would make.
    expect(merge.hasAttribute("disabled")).toBe(true);
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Opus" } });
    expect(merge.hasAttribute("disabled")).toBe(false);
  });

  it("names a model on its own that the row is named after", async () => {
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "gpt-6" } });
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    // gpt-6 would join a row named after it; the change says so.
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [GO]: "gpt-6", [OPUS]: "gpt-6", [PROXY]: "gpt-6", "gpt-6": "gpt-6" },
        seen_rows: { [OPUS]: [OPUS, PROXY], "gpt-6": [] },
      },
    ]);
  });

  it("says in place when a row changed on another device before it was saved", async () => {
    mock.conflicting.add("set_usage_model_merges");
    const dialog = await openFrom(GO);
    fireEvent.click(within(dialog).getByRole("checkbox", { name: OPUS }));
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    expect(within(dialog).getByRole("alert").textContent).toBe(
      "This row changed since it was shown; check it and try again.",
    );
    // The rows and merges are read again for the next try.
    expect(mock.requests.filter((body) => body.type === "get_usage_prices").length).toBeGreaterThan(
      1,
    );
  });

  it("offers each model once, however the ledger spells it", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: {
        ...prices,
        models: [
          ...prices.models,
          { model: " gpt-6 ", builtin: null },
          { model: ` ${PROXY}`, builtin: null },
        ],
      },
    };
    const dialog = await openFrom("gpt-6");
    const names = within(dialog)
      .getAllByRole("checkbox")
      .map((box) => box.getAttribute("aria-label"));
    expect(names).toEqual([OPUS, "gpt-6", GO]);
  });

  it("keeps an id the daemon does not trim apart from the one without it", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, models: [...prices.models, { model: "\uFEFFgpt-6", builtin: null }] },
    };
    const dialog = await openFrom("gpt-6");
    const names = within(dialog)
      .getAllByRole("checkbox")
      .map((box) => box.getAttribute("aria-label"));
    expect(names).toContain("gpt-6");
    expect(names).toContain("\uFEFFgpt-6");
  });

  it("filters the list and shows the daemon's refusal in place", async () => {
    mock.failing.add("set_usage_model_merges");
    const dialog = await openFrom("gpt-6");
    fireEvent.change(within(dialog).getByRole("searchbox", { name: "Filter models" }), {
      target: { value: "opencode" },
    });
    expect(within(dialog).queryByRole("checkbox", { name: "gpt-6" })).toBeNull();
    fireEvent.click(within(dialog).getByRole("checkbox", { name: GO }));
    await act(async () => fireEvent.click(within(dialog).getByRole("button", { name: "Merge" })));
    expect(within(dialog).getByRole("alert").textContent).toContain("already merged");
    expect(toasts.pushed).toEqual([]);
    expect(screen.getByRole("dialog", { name: "Merge models" })).toBeTruthy();
  });
});

describe("a daemon that predates merging", () => {
  it("offers no merging and shows its rows as they are", async () => {
    const { merged: _merged, ...older } = prices;
    const { merged: _reportMerged, ...plain } = report;
    mock.responses.get_usage_prices = { type: "usage_prices", prices: older };
    mock.responses.get_usage = {
      type: "usage_report",
      report: { ...plain, groups: [...report.groups, { key: PROXY, totals: totals() }] },
    };
    render(<UsagePage />);
    await screen.findAllByText(PROXY);
    expect(screen.queryByText("2 models", { exact: false })).toBeNull();
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    expect(await screen.findByRole("menuitem", { name: "Set custom price…" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Merge with…" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: "Unmerge" })).toBeNull();
  });
});

describe("a merged row on a phone", () => {
  beforeEach(() => stubPhoneLayout(true));
  afterEach(() => stubPhoneLayout(false));

  it("lists each model's own price and way out under its id", async () => {
    render(<UsagePage />);
    await screen.findAllByText(OPUS);
    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    // No submenus: each member's actions sit in the menu itself.
    expect(screen.queryByRole("menuitem", { name: `Actions for ${PROXY} in this row` })).toBeNull();
    const prices = await screen.findAllByRole("menuitem", { name: /custom price/ });
    expect(prices.map((item) => item.textContent)).toEqual([
      "Set custom price…",
      "Edit custom price…",
    ]);
    await act(async () => fireEvent.click(prices[1] as HTMLElement));
    const dialog = await screen.findByRole("dialog", { name: "Model prices" });
    expect(within(dialog).getByText(PROXY)).toBeTruthy();

    openMenu(screen.getByRole("button", { name: `Actions for ${OPUS}` }));
    await pick(`Remove ${OPUS} from this row`);
    // The row's namesake leaves a row of two: the row is taken apart.
    expect(merges()).toEqual([
      {
        type: "set_usage_model_merges",
        changes: { [OPUS]: null, [PROXY]: null },
        seen_rows: { [OPUS]: [OPUS, PROXY] },
      },
    ]);
  });
});
