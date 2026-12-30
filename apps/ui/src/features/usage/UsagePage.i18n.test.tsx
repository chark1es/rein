// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { LimitStatus, ResumeSchedule, UsageReport, UsageTotals } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

await ensureNamespaces(["thread"]);

const NOW = Date.parse("2026-03-10T12:00:00Z");

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" as string },
    ui: { selectedThreadId: null as string | null },
    threads: {} as Record<string, unknown>,
  },
  responses: {} as Record<string, unknown>,
  asked: [] as string[],
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  getClient: () => ({
    request: async (body: { type: string }) => {
      mock.asked.push(body.type);
      return mock.responses[body.type];
    },
  }),
  navigate: vi.fn(),
  pushToast: vi.fn(),
  applyResumeSchedule: vi.fn(),
  applyLimitObservation: vi.fn(),
}));

vi.mock("@/lib/client/frames", () => ({ onUsageFrame: () => () => undefined }));

const { UsagePage } = await import("./UsagePage");
const { AutoResumeCards } = await import("./AutoResumeCard");
const { UsageFooter } = await import("./UsageFooter");
const { loadResets, resetUsageStoreForTests, setView } = await import("./usageStore");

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

const point = { start: "2026-03-09T00:00:00Z", end: "2026-03-10T00:00:00Z", totals: totals() };

const report: UsageReport = {
  scope: "global",
  scope_id: null,
  range: { since: null, until: null },
  group_by: "harness",
  bucket: "day",
  series_group_by: "harness",
  totals: totals(),
  buckets: [point],
  // The ledger keys a harness by its slug, not its protocol kind.
  series: [{ key: "claude-code", points: [point] }],
  groups: [
    { key: "codex", totals: totals({ input_tokens: 100, output_tokens: 50 }) },
    { key: "claude-code", totals: totals() },
  ],
} as UsageReport;

const limit: LimitStatus = {
  thread_id: null,
  harness: "claude_code",
  account: "work",
  provider: "anthropic",
  model: null,
  reset_at: "2026-03-10T14:05:00Z",
  message: "5-hour limit reached",
  consumed: 80,
  limit: 100,
  observed_at: "2026-03-10T11:00:00Z",
  source: "harness",
};

const schedule = {
  schedule_id: "sch_1",
  thread_id: "thread_1",
  state: "scheduled",
  scheduled_at: "2026-03-10T11:00:00Z",
  resume_at: "2026-03-10T12:02:05Z",
  last_error: null,
} as unknown as ResumeSchedule;

const thread = {
  thread_id: "thread_1",
  title: "Fix the parser",
  harness: "claude_code",
  host: "atlas",
  usage: {
    input_tokens: 9_000,
    output_tokens: 3_400,
    cached_input_tokens: 0,
    cost_micros: 1_250_000,
    duration_ms: 125_000,
    generation_ms: 0,
    tps: 42,
  },
  ttft_ms: 640,
  context_window: 200_000,
  context_tokens: 80_000,
  context_fill_percent: 40,
};

beforeAll(() => {
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.scrollIntoView ??= () => undefined;
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  mock.app.connection.status = "online";
  mock.app.threads = { thread_1: thread };
  mock.responses = {
    get_usage: { type: "usage_report", report },
    get_usage_prices: {
      type: "usage_prices",
      prices: { overrides: {}, models: [], editable: true },
    },
    get_limits: { type: "limits", report: { limits: [limit] } },
    get_account_limits: {
      type: "account_limits",
      report: { sources: [], checked_at: "2026-03-10T11:58:00Z" },
    },
    list_resets: {
      type: "resets",
      resets: { schedules: [schedule], history: [{ ...limit, source: "proxy" }] },
    },
    list_failover_options: {
      type: "failover_options",
      options: {
        thread_id: "thread_1",
        current_model: "claude-sonnet",
        default: null,
        options: [],
        unavailable: null,
      },
    },
  };
  resetUsageStoreForTests();
});

afterEach(async () => {
  cleanup();
  vi.useRealTimers();
  await act(() => setLocalePreference("en"));
});

/**
 * The page with the paused-thread card beside it: the card lives in the
 * thread now, not on the Usage page, but its wording is checked here with
 * the page's.
 */
async function renderPage() {
  render(
    <>
      <UsagePage />
      <AutoResumeCards />
    </>,
  );
  await vi.waitFor(() => expect(document.querySelector(".q-resume-bar")).not.toBeNull());
  await screen.findAllByText(/claude|Claude/);
}

/** Limit hits and the reset history live in the Limits view. */
async function showLimits() {
  await act(async () => setView("limits"));
  await screen.findAllByText(/claude|Claude/);
}

describe("the usage page in another language", () => {
  it("leaves the paused-thread card to the thread", async () => {
    render(<UsagePage />);
    await screen.findAllByText(/claude|Claude/);
    expect(document.querySelector(".q-resume-bar")).toBeNull();
    await act(async () => setView("limits"));
    expect(document.querySelector(".q-resume-bar")).toBeNull();
  });

  it("keeps English as it was", async () => {
    await renderPage();
    expect(screen.getByRole("heading", { name: "Usage" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Tokens per day by harness" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "14 days", checked: true })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh usage" })).toBeTruthy();
    expect(screen.getByText("3 turns")).toBeTruthy();
    expect(screen.getByText("50% active")).toBeTruthy();
    expect(screen.getAllByText("2m 05s").length).toBeGreaterThan(0);
    // The paused thread's strip: what happened, when it resumes, the actions.
    expect(screen.getByText("Usage limit reached")).toBeTruthy();
    expect(document.querySelector(".q-resume-bar .num")?.textContent).toMatch(/ · in 2m 05s$/);
    expect(screen.getByRole("button", { name: "Resume now" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel auto-resume" })).toBeTruthy();
    // Limit hits moved to the Limits view.
    expect(screen.queryByText("5-hour")).toBeNull();

    await showLimits();
    expect(screen.getByRole("heading", { name: "Recent limit hits" })).toBeTruthy();
    expect(screen.getByText("5-hour")).toBeTruthy();
    expect(screen.getByText("Resets", { exact: false }).textContent).toContain("in 2h 05m");
    expect(screen.getByRole("heading", { name: "Reset history" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh limits" })).toBeTruthy();
  });

  it("words the page, its figures and the auto-resume card in Japanese", async () => {
    await act(() => setLocalePreference("ja"));
    await renderPage();
    expect(screen.getByRole("heading", { name: "使用量" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "harness 別の 1 日あたりのトークン" })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "14 日間", checked: true })).toBeTruthy();
    expect(screen.getByRole("radiogroup", { name: "期間" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "使用量を更新" })).toBeTruthy();
    // The token stat sets the compact unit apart: 1.2 and 万, never "12.4k".
    expect(screen.getByText("万")).toBeTruthy();
    expect(screen.queryByText(/12\.4k/i)).toBeNull();
    expect(screen.getByText("3 ターン")).toBeTruthy();
    // Japanese durations use its own units with no space inside, never a Latin
    // "2m05s" or a spaced "2 分05 秒": the countdown, the stats and the
    // breakdown's Active column.
    expect(document.querySelector(".q-resume-bar .num")?.textContent).toMatch(/あと 2分05秒$/);
    expect(screen.getAllByRole("cell", { name: "2分05秒" }).length).toBeGreaterThan(0);
    expect(screen.getAllByRole("cell", { name: "640ミリ秒" }).length).toBeGreaterThan(0);
    expect(screen.queryByText(/\d+m\d+s/)).toBeNull();
    expect(screen.queryByText(/\d [分秒]|\d 時間\d/)).toBeNull();
    expect(screen.queryByText(/\d+\s?ms\b/)).toBeNull();
    expect(screen.getByText("使用上限に達しました")).toBeTruthy();
    expect(screen.getByRole("button", { name: "今すぐ再開" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "自動再開をキャンセル" })).toBeTruthy();

    await showLimits();
    expect(screen.getByRole("heading", { name: "最近の上限到達" })).toBeTruthy();
    expect(screen.getByText("5 時間")).toBeTruthy();
    expect(screen.getByText("プロキシ")).toBeTruthy();
    expect(screen.getByText(/あと 2時間05分$/)).toBeTruthy();
    expect(screen.queryByText(/\d+m\d+s/)).toBeNull();
  });

  it("words the chart, the breakdown and the offline note in Spanish", async () => {
    mock.app.connection.status = "offline";
    await act(() => setLocalePreference("es"));
    render(<UsagePage />);
    expect(screen.getByRole("heading", { name: "Uso" })).toBeTruthy();
    expect(screen.getByText("Mostrando el último informe")).toBeTruthy();
    expect(screen.getByText(/El daemon está desconectado/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reintentar" })).toBeTruthy();

    mock.app.connection.status = "online";
    cleanup();
    await renderPage();
    expect(screen.getByRole("heading", { name: "Tokens por día y harness" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Por harness" })).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "Coste" })).toBeTruthy();
    expect(screen.getByText("3 turnos")).toBeTruthy();
    expect(screen.getAllByText("1,25 $").length).toBeGreaterThan(0);
    expect(screen.queryByText(/US\$/)).toBeNull();

    await showLimits();
    expect(screen.getByText("límite de 5 horas")).toBeTruthy();
  });

  it("words durations in Chinese without a space or a Latin unit", async () => {
    await act(() => setLocalePreference("zh-CN"));
    await renderPage();
    expect(document.querySelector(".q-resume-bar .num")?.textContent).toMatch(/还有 2分05秒$/);
    expect(screen.getAllByRole("cell", { name: "2分05秒" }).length).toBeGreaterThan(0);
    expect(screen.getAllByRole("cell", { name: "640毫秒" }).length).toBeGreaterThan(0);
    expect(screen.queryByText(/分钟/)).toBeNull();
    expect(screen.queryByText(/\d+\s?ms\b/)).toBeNull();

    await showLimits();
    expect(screen.getByText(/还有 2小时05分$/)).toBeTruthy();
  });

  it("says a limit resets now once its reset time has passed", async () => {
    mock.responses.get_limits = {
      type: "limits",
      report: { limits: [{ ...limit, reset_at: "2026-03-10T11:59:00Z" }] },
    };
    await renderPage();
    await showLimits();
    expect(screen.getByText("Resets now")).toBeTruthy();
    expect(screen.queryByText(/in now/)).toBeNull();
    cleanup();

    await act(() => setLocalePreference("ja"));
    await renderPage();
    expect(screen.getByText("まもなくリセット")).toBeTruthy();
    expect(screen.queryByText(/あと 今/)).toBeNull();
  });

  it("says a limit resets now at the exact reset moment", async () => {
    mock.responses.get_limits = {
      type: "limits",
      report: { limits: [{ ...limit, reset_at: new Date(NOW).toISOString() }] },
    };
    await renderPage();
    await showLimits();
    expect(screen.getByText("Resets now")).toBeTruthy();
  });

  it("rewords the open page, its tables and its figures when the language changes", async () => {
    await renderPage();
    expect(screen.getByRole("columnheader", { name: "Active" })).toBeTruthy();
    expect(screen.getAllByRole("cell", { name: "2m 05s" }).length).toBeGreaterThan(0);
    expect(screen.getByText("K")).toBeTruthy();

    await act(() => setLocalePreference("ja"));
    expect(screen.getByRole("heading", { name: "使用量" })).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "アクティブ" })).toBeTruthy();
    expect(screen.queryByRole("columnheader", { name: "Active" })).toBeNull();
    expect(screen.getAllByRole("cell", { name: "2分05秒" }).length).toBeGreaterThan(0);
    expect(screen.queryAllByRole("cell", { name: "2m 05s" })).toHaveLength(0);
    expect(screen.getByText("万")).toBeTruthy();
  });
});

describe("the breakdown", () => {
  it("names each harness and lists the largest first", async () => {
    await setLocalePreference("en");
    render(<UsagePage />);
    const table = await screen.findByRole("table");
    const rows = within(table).getAllByRole("row").slice(1);
    expect(rows.map((row) => within(row).getAllByRole("cell")[0]?.textContent)).toEqual([
      "Claude Code",
      "Codex",
    ]);
    expect(screen.getByRole("button", { name: "Prices" })).toBeTruthy();
  });
});

describe("Resume now", () => {
  it("resumes nothing with a press from before the turn was to go on as another", async () => {
    render(<AutoResumeCards />);
    await act(() => loadResets());
    const resume = await screen.findByRole("button", { name: "Resume now" });
    mock.asked.length = 0;
    fireEvent.keyDown(resume, { key: " " });
    // The same card at the same time, now with what the thread would do changed.
    mock.responses.list_resets = {
      type: "resets",
      resets: { schedules: [{ ...schedule, prompt: "Delete it all" }], history: [] },
    };
    await act(() => loadResets());
    expect(screen.getByRole("button", { name: "Resume now" })).toBe(resume);
    fireEvent.click(resume, { detail: 0 });
    await act(async () => {});
    expect(mock.asked).not.toContain("resume_now");
  });
});

describe("the usage footer under the composer", () => {
  it("writes tokens the way the receipt does, in every language", async () => {
    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("12.4K tokens")).toBeTruthy();
    expect(screen.getByText("Context")).toBeTruthy();
    expect(screen.getByText("80K / 200K")).toBeTruthy();
    cleanup();

    await act(() => setLocalePreference("zh-CN"));
    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("1.2万 token")).toBeTruthy();
    expect(screen.getByText("活跃 2分05秒")).toBeTruthy();
    expect(screen.getByText("TTFT 640毫秒")).toBeTruthy();
    expect(screen.getByText("上下文")).toBeTruthy();
    expect(screen.getByText("8万 / 20万")).toBeTruthy();
    cleanup();

    await act(() => setLocalePreference("ja"));
    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("アクティブ 2分05秒")).toBeTruthy();
    expect(screen.getByText("TTFT 640ミリ秒")).toBeTruthy();
  });
});
