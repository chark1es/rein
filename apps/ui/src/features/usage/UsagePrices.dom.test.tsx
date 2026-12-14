// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { UsagePrices } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  state: {
    prices: null as UsagePrices | null,
    pricesLoading: false,
    pricesSaving: false,
    pricesError: null,
  },
  savePrices: vi.fn(async (_changes: unknown) => true),
  loadPrices: vi.fn(async () => {}),
}));

vi.mock("./usageStore", () => ({
  useUsage: (selector: (state: unknown) => unknown) => selector(mock.state),
  loadPrices: mock.loadPrices,
  savePrices: mock.savePrices,
}));

const { checkRow, dollarsText, parseDollars, UsagePricesDialog } = await import("./UsagePrices");

beforeAll(async () => {
  await ensureNamespaces(["usage"]);
});

const saved: UsagePrices = {
  overrides: {
    "claude-sonnet-5-5": {
      input_per_million: 3_000_000,
      output_per_million: 15_000_000,
      cache_read_per_million: 300_000,
      cache_write_per_million: null,
    },
  },
  models: [
    {
      model: "claude-sonnet-5-5",
      builtin: {
        input_per_million: 3_000_000,
        output_per_million: 15_000_000,
        cache_read_per_million: 300_000,
        cache_write_per_million: 3_750_000,
      },
    },
    { model: "opencode-go/deepseek-v4.1-flash", builtin: null },
  ],
  editable: true,
};

beforeEach(() => {
  mock.state.prices = saved;
  mock.state.pricesLoading = false;
  mock.state.pricesSaving = false;
  mock.savePrices.mockClear();
});

afterEach(cleanup);

describe("price text", () => {
  it("reads dollars per million and writes them back without float noise", () => {
    expect(parseDollars("3")).toBe(3_000_000);
    expect(parseDollars("0,30")).toBe(300_000);
    expect(parseDollars(".125")).toBe(125_000);
    expect(parseDollars("0")).toBe(0);
    expect(parseDollars("-1")).toBeNull();
    expect(parseDollars("1e3")).toBeNull();
    expect(parseDollars("100001")).toBeNull();
    // A thousands separator is refused, not read as a decimal mark.
    expect(parseDollars("1,000")).toBeNull();
    expect(parseDollars("1,5")).toBe(1_500_000);
    expect(parseDollars("0,075")).toBe(75_000);
    expect(parseDollars("12,345,678")).toBeNull();
    expect(dollarsText(300_000)).toBe("0.3");
    expect(dollarsText(3_000_000)).toBe("3");
    expect(dollarsText(1_250_000)).toBe("1.25");
    expect(dollarsText(null)).toBe("");
  });

  it("checks a row the way the daemon will", () => {
    const row = (model: string, input: string, output: string) => ({
      id: "r",
      model,
      isNew: true,
      removed: false,
      values: {
        input_per_million: input,
        output_per_million: output,
        cache_read_per_million: "",
        cache_write_per_million: "",
      },
    });
    expect(checkRow(row("", "", ""), {}, new Set())).toEqual({ kind: "empty" });
    expect(checkRow(row("m", "", "1"), {}, new Set())).toMatchObject({ message: "required" });
    expect(checkRow(row("m", "x", "1"), {}, new Set())).toMatchObject({ message: "number" });
    expect(checkRow(row("m", "1", "1"), {}, new Set(["m"]))).toMatchObject({
      message: "duplicate",
    });
    expect(checkRow(row(" m ", "1", "2"), {}, new Set())).toEqual({
      kind: "change",
      model: "m",
      price: {
        input_per_million: 1_000_000,
        output_per_million: 2_000_000,
        cache_read_per_million: null,
        cache_write_per_million: null,
      },
    });
  });
});

describe("the price editor", () => {
  it("adds a price for a model that ran and saves it in millionths", async () => {
    const onOpenChange = vi.fn();
    render(<UsagePricesDialog open onOpenChange={onOpenChange} />);
    expect(screen.getByText("claude-sonnet-5-5")).toBeTruthy();
    const save = screen.getByRole("button", { name: "Save prices" });
    expect(save.hasAttribute("disabled") || save.getAttribute("data-disabled") !== null).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "Add model" }));
    fireEvent.change(screen.getByRole("combobox", { name: "Model ID" }), {
      target: { value: "opencode-go/deepseek-v4.1-flash" },
    });
    fireEvent.change(
      screen.getByRole("textbox", { name: "Input price for opencode-go/deepseek-v4.1-flash" }),
      { target: { value: "0.27" } },
    );
    fireEvent.change(
      screen.getByRole("textbox", { name: "Output price for opencode-go/deepseek-v4.1-flash" }),
      { target: { value: "1.1" } },
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save prices" }));
    });
    expect(mock.savePrices).toHaveBeenCalledWith({
      "opencode-go/deepseek-v4.1-flash": {
        input_per_million: 270_000,
        output_per_million: 1_100_000,
        cache_read_per_million: null,
        cache_write_per_million: null,
      },
    });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it("saves a model whose id is __proto__ like any other", async () => {
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Add model" }));
    fireEvent.change(screen.getByRole("combobox", { name: "Model ID" }), {
      target: { value: "__proto__" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Input price for __proto__" }), {
      target: { value: "1" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Output price for __proto__" }), {
      target: { value: "2" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save prices" }));
    });
    const sent = mock.savePrices.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(Object.hasOwn(sent, "__proto__")).toBe(true);
    expect(JSON.parse(JSON.stringify(sent))).toEqual({
      ["__proto__"]: {
        input_per_million: 1_000_000,
        output_per_million: 2_000_000,
        cache_read_per_million: null,
        cache_write_per_million: null,
      },
    });
  });

  it("keeps a price on the exact id the daemon keeps, U+FEFF included", async () => {
    // The daemon trims Unicode white space only; U+FEFF is part of this id,
    // so its price must not land on plain "a".
    render(<UsagePricesDialog open onOpenChange={() => {}} initialModel={"\uFEFFa"} />);
    // Testing Library folds U+FEFF into the space before it when it reads names.
    fireEvent.change(screen.getByRole("textbox", { name: "Input price for a" }), {
      target: { value: "1" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Output price for a" }), {
      target: { value: "2" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save prices" }));
    });
    const sent = mock.savePrices.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(Object.keys(sent)).toEqual(["\uFEFFa"]);
    // Another spelling that differs only by white space is the same model.
    const row = (model: string) => ({
      id: "r",
      model,
      isNew: true,
      removed: false,
      values: {
        input_per_million: "1",
        output_per_million: "1",
        cache_read_per_million: "",
        cache_write_per_million: "",
      },
    });
    expect(checkRow(row("\u0085a\u3000"), {}, new Set())).toMatchObject({ model: "a" });
    expect(checkRow(row("\uFEFFa"), {}, new Set(["a"]))).toMatchObject({ kind: "change" });
  });

  it("opens the saved price of a ledger id with white space the daemon trims", () => {
    mock.state.prices = {
      ...saved,
      overrides: {
        a: {
          input_per_million: 1_000_000,
          output_per_million: 2_000_000,
          cache_read_per_million: null,
          cache_write_per_million: null,
        },
      },
      models: [
        { model: "\u0085a", builtin: null },
        { model: "b ", builtin: null },
      ],
    };
    render(<UsagePricesDialog open onOpenChange={() => {}} initialModel={"\u0085a"} />);
    // No second, duplicate draft: the saved row for "a" is the one opened.
    expect(screen.queryByRole("combobox", { name: "Model ID" })).toBeNull();
    expect(screen.getByRole("textbox", { name: "Input price for a" })).toHaveProperty("value", "1");
    expect(screen.queryByRole("alert")).toBeNull();
    // Suggestions are the trimmed ids, without the one already listed.
    const options = [...document.querySelectorAll("datalist option")].map((node) =>
      node.getAttribute("value"),
    );
    expect(options).toEqual(["b"]);
  });

  it("keeps the built-in rate when a white-space spelling of the same id has none", () => {
    mock.state.prices = {
      ...saved,
      overrides: {},
      // The daemon prices the plain id; the stray spelling sorts after it.
      models: [
        ...saved.models.filter((entry) => entry.model === "claude-sonnet-5-5"),
        { model: "claude-sonnet-5-5\u0085", builtin: null },
      ],
    };
    render(<UsagePricesDialog open onOpenChange={() => {}} initialModel="claude-sonnet-5-5" />);
    const input = screen.getByRole("textbox", {
      name: "Input price for claude-sonnet-5-5",
    }) as HTMLInputElement;
    expect(input.placeholder).toBe("3");
  });

  it("returns a model to the built-in price", async () => {
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    fireEvent.click(
      screen.getByRole("button", { name: "Go back to the built-in price for claude-sonnet-5-5" }),
    );
    expect(screen.getByText("Back to the built-in price after saving")).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save prices" }));
    });
    expect(mock.savePrices).toHaveBeenCalledWith({ "claude-sonnet-5-5": null });
  });

  it("names what is missing instead of saving a half-filled row", async () => {
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Add model" }));
    fireEvent.change(screen.getByRole("combobox", { name: "Model ID" }), {
      target: { value: "team/model-x" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Input price for team/model-x" }), {
      target: { value: "1" },
    });
    // Nothing is called missing while the row is still being filled in.
    expect(screen.queryByRole("alert")).toBeNull();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save prices" }));
    });
    expect(mock.savePrices).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toBe("Input and output prices are required.");
  });

  it("says at once when a typed price cannot be read", () => {
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    fireEvent.change(screen.getByRole("textbox", { name: "Output price for claude-sonnet-5-5" }), {
      target: { value: "abc" },
    });
    expect(screen.getByRole("alert").textContent).toBe("Enter a price from 0 to 100,000.");
  });

  it("hints that a blank cache rate costs the input rate typed in the row", () => {
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    const read = screen.getByRole("textbox", {
      name: "Cache read price for claude-sonnet-5-5",
    }) as HTMLInputElement;
    const write = screen.getByRole("textbox", {
      name: "Cache write price for claude-sonnet-5-5",
    }) as HTMLInputElement;
    expect(write.placeholder).toBe("3");
    fireEvent.change(screen.getByRole("textbox", { name: "Input price for claude-sonnet-5-5" }), {
      target: { value: "2" },
    });
    expect(write.placeholder).toBe("2");
    expect(read.value).toBe("0.3");
  });

  it("never turns untouched rows into changes when the prices reload", () => {
    const { rerender } = render(<UsagePricesDialog open onOpenChange={() => {}} />);
    // Another device saves a new rate while this editor is open.
    mock.state.prices = {
      ...saved,
      overrides: {
        "claude-sonnet-5-5": {
          input_per_million: 9_000_000,
          output_per_million: 15_000_000,
          cache_read_per_million: 300_000,
          cache_write_per_million: null,
        },
      },
    };
    rerender(<UsagePricesDialog open onOpenChange={() => {}} />);
    const save = screen.getByRole("button", { name: "Save prices" });
    expect(save.hasAttribute("disabled") || save.getAttribute("data-disabled") !== null).toBe(true);
  });

  it("only shows the prices on a device that cannot change them", () => {
    mock.state.prices = { ...saved, editable: false };
    render(<UsagePricesDialog open onOpenChange={() => {}} />);
    expect(screen.getByText("This device can view prices but not change them.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Save prices" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add model" })).toBeNull();
  });
});
