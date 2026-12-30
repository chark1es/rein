import { PlusIcon, RotateCcwIcon, Undo2Icon, XIcon } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { LoadingAnnouncement, Skeleton } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";
import type { ModelPriceOverride, UsagePrices } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { trimModelId } from "@/lib/model-id";
import { cn } from "@/lib/utils";

import { loadPrices, savePrices, useUsage } from "./usageStore";

/** The four rates, in the order the editor shows them. */
export const PRICE_FIELDS = [
  "input_per_million",
  "output_per_million",
  "cache_read_per_million",
  "cache_write_per_million",
] as const;
export type PriceField = (typeof PRICE_FIELDS)[number];

/** Input and output must be set; a blank cache rate costs what input costs. */
const OPTIONAL: ReadonlySet<PriceField> = new Set([
  "cache_read_per_million",
  "cache_write_per_million",
]);

/** The daemon refuses a rate above $100,000 per million tokens. */
export const MAX_DOLLARS_PER_MILLION = 100_000;

/** Millionths of a dollar per million tokens as the dollars a person types. */
export function dollarsText(micros: number | null | undefined): string {
  if (micros === null || micros === undefined) return "";
  // Six decimals is the whole precision the daemon keeps; trailing zeros go.
  return (micros / 1_000_000).toFixed(6).replace(/\.?0+$/, "");
}

/**
 * Dollars typed by a person as millionths of a dollar, or null when the text
 * is not a price. A comma works as the decimal mark.
 */
export function parseDollars(text: string): number | null {
  const trimmed = text.trim();
  // "1,000" could be a thousand or one; refuse it rather than guess. A comma
  // is a decimal mark unless the text reads as a grouped whole number, so
  // "0,075" is three-quarters of a cent.
  if (/^[1-9]\d{0,2}(,\d{3})+$/.test(trimmed)) return null;
  const raw = trimmed.replace(",", ".");
  if (!/^(?:\d+(?:\.\d*)?|\.\d+)$/.test(raw)) return null;
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 0 || value > MAX_DOLLARS_PER_MILLION) return null;
  return Math.round(value * 1_000_000);
}

type Values = Record<PriceField, string>;

type Row = {
  id: string;
  model: string;
  /** Typed in this dialog rather than already saved. */
  isNew: boolean;
  /** A saved price the person asked to take away. */
  removed: boolean;
  values: Values;
};

function valuesOf(price: ModelPriceOverride | null | undefined): Values {
  return {
    input_per_million: dollarsText(price?.input_per_million),
    output_per_million: dollarsText(price?.output_per_million),
    cache_read_per_million: dollarsText(price?.cache_read_per_million),
    cache_write_per_million: dollarsText(price?.cache_write_per_million),
  };
}

function rowsOf(prices: UsagePrices | null): Row[] {
  if (!prices) return [];
  return Object.entries(prices.overrides).map(([model, price]) => ({
    id: `saved:${model}`,
    model,
    isNew: false,
    removed: false,
    values: valuesOf(price),
  }));
}

type RowCheck =
  | { kind: "unchanged" }
  | { kind: "empty" }
  | { kind: "error"; message: "model" | "duplicate" | "required" | "number" }
  | { kind: "change"; model: string; price: ModelPriceOverride | null };

/** What saving a row would do, or why it cannot be saved. */
export function checkRow(
  row: Row,
  saved: Partial<Record<string, ModelPriceOverride>>,
  otherModels: ReadonlySet<string>,
): RowCheck {
  const model = trimModelId(row.model);
  if (row.removed) return { kind: "change", model, price: null };
  const blank = PRICE_FIELDS.every((field) => row.values[field].trim() === "");
  if (row.isNew && model === "" && blank) return { kind: "empty" };
  if (model === "") return { kind: "error", message: "model" };
  if (row.isNew && (Object.hasOwn(saved, model) || otherModels.has(model))) {
    return { kind: "error", message: "duplicate" };
  }
  const rates: Partial<Record<PriceField, number | null>> = {};
  for (const field of PRICE_FIELDS) {
    const text = row.values[field].trim();
    if (text === "") {
      if (!OPTIONAL.has(field)) return { kind: "error", message: "required" };
      rates[field] = null;
      continue;
    }
    const micros = parseDollars(text);
    if (micros === null) return { kind: "error", message: "number" };
    rates[field] = micros;
  }
  const price: ModelPriceOverride = {
    input_per_million: rates.input_per_million ?? 0,
    output_per_million: rates.output_per_million ?? 0,
    cache_read_per_million: rates.cache_read_per_million ?? null,
    cache_write_per_million: rates.cache_write_per_million ?? null,
  };
  const before = saved[model];
  if (
    !row.isNew &&
    before &&
    before.input_per_million === price.input_per_million &&
    before.output_per_million === price.output_per_million &&
    (before.cache_read_per_million ?? null) === price.cache_read_per_million &&
    (before.cache_write_per_million ?? null) === price.cache_write_per_million
  ) {
    return { kind: "unchanged" };
  }
  return { kind: "change", model, price };
}

/** The price grid's header and two rows while the prices are read. */
function PricesSkeleton() {
  return (
    <table className="q-price-grid q-skel-wait" aria-hidden>
      <tbody>
        <tr className="q-price-row q-price-head">
          <td>
            <Skeleton className="h-2.5 w-12 rounded-sm" />
          </td>
          {PRICE_FIELDS.map((field) => (
            <td key={field} className="q-price-rate">
              <Skeleton className="ms-auto h-2.5 w-10 rounded-sm" />
            </td>
          ))}
          <td />
        </tr>
        {["a", "b"].map((key) => (
          <tr key={key} className="q-price-row">
            <td className="q-price-model">
              <Skeleton className="h-3 w-36 rounded-sm" />
            </td>
            {PRICE_FIELDS.map((field) => (
              <td key={field} className="q-price-cell">
                <Skeleton className="h-8 rounded-md" />
              </td>
            ))}
            <td className="q-price-act">
              <Skeleton className="size-7 rounded-md" />
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/**
 * Custom prices per model, in US dollars per million tokens.
 *
 * A price replaces both the built-in table and the harness's own cost for
 * that model, for past turns too. Every change is saved at once with Save;
 * Cancel leaves the prices as they were.
 */
export function UsagePricesDialog({
  open,
  onOpenChange,
  initialModel = null,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Start with a row for this model (from a "By model" row). */
  initialModel?: string | null;
}) {
  const { t } = useTranslation("usage");
  const prices = useUsage((state) => state.prices);
  const loading = useUsage((state) => state.pricesLoading);
  const saving = useUsage((state) => state.pricesSaving);
  const error = useUsage((state) => state.pricesError);
  const [rows, setRows] = useState<Row[]>([]);
  const [tried, setTried] = useState(false);
  const nextId = useRef(0);
  const focusId = useRef<string | null>(null);
  const listId = useId();

  // Each opening reads the prices again and starts from what is saved; edits
  // from a cancelled session do not come back. Rows are built once per
  // opening, after that read, so a late answer cannot wipe what was typed.
  const built = useRef(false);
  // The saved prices the rows were built from. A row is an edit only when it
  // differs from these, so prices reloaded while the editor is open (another
  // device saved, a reconnect) never turn untouched rows into changes.
  const snapshot = useRef<Partial<Record<string, ModelPriceOverride>>>({});
  const [asked, setAsked] = useState(false);
  useEffect(() => {
    if (!open) {
      built.current = false;
      setAsked(false);
      return;
    }
    setTried(false);
    setAsked(true);
    void loadPrices();
  }, [open]);

  const loaded = prices !== null && asked && !loading;
  // biome-ignore lint/correctness/useExhaustiveDependencies: built once per opening, from the read it started
  useEffect(() => {
    if (!open || !loaded || !prices || built.current) return;
    built.current = true;
    snapshot.current = prices.overrides;
    const base = rowsOf(prices);
    if (initialModel) {
      // Trimmed on both sides, as the daemon keeps ids: a ledger id with
      // stray white space opens the price saved under the trimmed id.
      const wanted = trimModelId(initialModel);
      const existing = base.find((row) => trimModelId(row.model) === wanted);
      if (existing) {
        focusId.current = existing.id;
      } else {
        const id = `new:${nextId.current++}`;
        focusId.current = id;
        base.push({
          id,
          model: initialModel,
          isNew: true,
          removed: false,
          values: valuesOf(null),
        });
      }
    }
    setRows(base);
  }, [open, loaded]);

  // Another machine's prices replace these entirely: start over from them.
  useEffect(() => {
    if (open && prices === null) built.current = false;
  }, [open, prices]);
  const saved = snapshot.current;
  const editable = prices?.editable ?? false;
  // Keyed by trimmed id. When a ledger spelling with stray white space and
  // the plain id meet on one key, the plain id's entry wins (it is the one
  // the daemon prices), and any known rate beats none.
  const builtin = useMemo(() => {
    const map = new Map<string, UsagePrices["models"][number]["builtin"]>();
    const exact = new Set<string>();
    for (const entry of prices?.models ?? []) {
      const key = trimModelId(entry.model);
      const plain = entry.model === key;
      if (exact.has(key) && !plain) continue;
      if (!plain && map.has(key) && !entry.builtin) continue;
      map.set(key, entry.builtin);
      if (plain) exact.add(key);
    }
    return map;
  }, [prices]);
  const checks = rows.map((row) => {
    const others = new Set(
      rows
        .filter((other) => other.id !== row.id && other.isNew)
        .map((other) => trimModelId(other.model)),
    );
    return checkRow(row, saved, others);
  });
  const changes = checks.flatMap((check) => (check.kind === "change" ? [check] : []));
  const invalid = checks.some((check) => check.kind === "error");
  const suggestions = [
    ...new Set((prices?.models ?? []).map((entry) => trimModelId(entry.model))),
  ].filter((model) => model !== "" && !rows.some((row) => trimModelId(row.model) === model));

  const update = (id: string, next: (row: Row) => Row) =>
    setRows((current) => current.map((row) => (row.id === id ? next(row) : row)));

  const addRow = () => {
    const id = `new:${nextId.current++}`;
    focusId.current = id;
    setRows((current) => [
      ...current,
      { id, model: "", isNew: true, removed: false, values: valuesOf(null) },
    ]);
  };

  const save = async () => {
    setTried(true);
    if (invalid || changes.length === 0) return;
    // Built as own entries: a plain assignment would treat a model named
    // "__proto__" as the object's prototype and drop it from the request.
    const body: Record<string, ModelPriceOverride | null> = Object.fromEntries(
      changes.map((change) => [change.model, change.price]),
    );
    if (await savePrices(body)) onOpenChange(false);
  };

  const fieldLabel = (field: PriceField) => t(`prices.field.${field}`);
  // Input and output hint at the built-in price. A blank cache rate costs
  // what input costs, so its hint is the input rate typed in this row.
  const placeholder = (row: Row, field: PriceField): string => {
    if (OPTIONAL.has(field)) {
      const input = parseDollars(row.values.input_per_million);
      return input === null ? t("prices.inputRate") : dollarsText(input);
    }
    const known = builtin.get(trimModelId(row.model));
    return known ? dollarsText(known[field]) : "0.00";
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="xl">
        <DialogHeader>
          <DialogTitle>{t("prices.title")}</DialogTitle>
          <DialogDescription>{t("prices.description")}</DialogDescription>
        </DialogHeader>
        {/* Outside the busy body, so the change is announced. */}
        {!loaded && !error ? <LoadingAnnouncement label={t("prices.loadingStatus")} /> : null}
        <DialogBody aria-busy={(!loaded && !error) || undefined}>
          {!loaded ? (
            error ? (
              <p className="q-faint m-0" role="alert">
                {errorWords(error).message}
              </p>
            ) : (
              <PricesSkeleton />
            )
          ) : (
            <>
              {editable ? null : <p className="q-faint m-0 text-xs">{t("prices.readOnly")}</p>}
              <table className="q-price-grid" aria-label={t("prices.title")}>
                <thead>
                  <tr className="q-price-row q-price-head">
                    <th>{t("prices.model")}</th>
                    {PRICE_FIELDS.map((field) => (
                      <th key={field} className="q-price-rate">
                        {fieldLabel(field)}
                      </th>
                    ))}
                    <th>
                      <span className="sr-only">{t("prices.actions")}</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {rows.length === 0 ? (
                    <tr>
                      <td className="q-price-empty" colSpan={6}>
                        {t("prices.empty")}
                      </td>
                    </tr>
                  ) : (
                    rows.map((row, index) => {
                      const check = checks[index];
                      // A missing model or price is named once Save was
                      // pressed; a price that cannot be read, or a model
                      // listed twice, as soon as it is typed.
                      const shown =
                        check?.kind === "error" &&
                        (tried || check.message === "number" || check.message === "duplicate")
                          ? check.message
                          : null;
                      const name = trimModelId(row.model) || t("prices.newModel");
                      return (
                        <tr key={row.id} className={cn("q-price-row", row.removed && "is-removed")}>
                          <td className="q-price-model">
                            {row.isNew ? (
                              <Input
                                value={row.model}
                                ref={(node) => {
                                  if (node && focusId.current === row.id) {
                                    node.focus();
                                    focusId.current = null;
                                  }
                                }}
                                aria-label={t("prices.modelId")}
                                aria-invalid={
                                  shown === "model" || shown === "duplicate" ? true : undefined
                                }
                                placeholder={t("prices.modelId")}
                                list={listId}
                                autoComplete="off"
                                spellCheck={false}
                                disabled={!editable || saving}
                                className="q-mono"
                                onChange={(event) =>
                                  update(row.id, (current) => ({
                                    ...current,
                                    model: event.target.value,
                                  }))
                                }
                              />
                            ) : (
                              <span className="q-mono q-price-id" title={row.model}>
                                {row.model}
                              </span>
                            )}
                            {shown ? (
                              <span className="q-price-error" role="alert">
                                {t(`prices.error.${shown}`)}
                              </span>
                            ) : null}
                          </td>
                          {row.removed ? (
                            <td className="q-price-removed" colSpan={4}>
                              {t("prices.removed")}
                            </td>
                          ) : (
                            PRICE_FIELDS.map((field) => (
                              <td key={field} className="q-price-cell">
                                <span className="q-price-cell-label" aria-hidden>
                                  {fieldLabel(field)}
                                </span>
                                <Input
                                  value={row.values[field]}
                                  ref={
                                    !row.isNew && field === "input_per_million"
                                      ? (node) => {
                                          // Opened from this model's cost: start on its price.
                                          if (node && focusId.current === row.id) {
                                            node.focus();
                                            node.scrollIntoView?.({ block: "nearest" });
                                            focusId.current = null;
                                          }
                                        }
                                      : undefined
                                  }
                                  inputMode="decimal"
                                  autoComplete="off"
                                  aria-label={t("prices.fieldFor", {
                                    field: fieldLabel(field),
                                    model: name,
                                  })}
                                  aria-invalid={
                                    (shown === "required" &&
                                      !OPTIONAL.has(field) &&
                                      row.values[field].trim() === "") ||
                                    (shown === "number" &&
                                      row.values[field].trim() !== "" &&
                                      parseDollars(row.values[field]) === null)
                                      ? true
                                      : undefined
                                  }
                                  placeholder={placeholder(row, field)}
                                  disabled={!editable || saving}
                                  className="q-num text-right"
                                  onChange={(event) => {
                                    const value = event.target.value;
                                    update(row.id, (current) => ({
                                      ...current,
                                      values: { ...current.values, [field]: value },
                                    }));
                                  }}
                                />
                              </td>
                            ))
                          )}
                          <td className="q-price-act">
                            <Tip
                              lazy
                              label={
                                row.isNew
                                  ? t("prices.discardRowShort")
                                  : row.removed
                                    ? t("prices.undoResetShort")
                                    : t("prices.resetShort")
                              }
                            >
                              <Button
                                variant="ghost"
                                size="icon"
                                disabled={!editable || saving}
                                aria-label={
                                  row.isNew
                                    ? t("prices.discardRow", { model: name })
                                    : row.removed
                                      ? t("prices.undoReset", { model: name })
                                      : t("prices.reset", { model: name })
                                }
                                onClick={() => {
                                  if (row.isNew) {
                                    setRows((current) =>
                                      current.filter((item) => item.id !== row.id),
                                    );
                                  } else {
                                    update(row.id, (current) => ({
                                      ...current,
                                      removed: !current.removed,
                                    }));
                                  }
                                }}
                              >
                                {row.isNew ? (
                                  <XIcon aria-hidden />
                                ) : row.removed ? (
                                  <Undo2Icon aria-hidden />
                                ) : (
                                  <RotateCcwIcon aria-hidden />
                                )}
                              </Button>
                            </Tip>
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
              <datalist id={listId}>
                {suggestions.map((model) => (
                  <option key={model} value={model} />
                ))}
              </datalist>
              {editable ? (
                <div>
                  <Button variant="ghost" size="sm" disabled={saving} onClick={addRow}>
                    <PlusIcon aria-hidden />
                    {t("prices.add")}
                  </Button>
                </div>
              ) : null}
              <p className="q-faint m-0 text-xs">{t("prices.hint")}</p>
              {error && loaded ? (
                <p className="m-0 text-xs text-destructive" role="alert">
                  {errorWords(error).message}
                </p>
              ) : null}
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            <SwapLabel labels={[t("prices.close"), t("prices.cancel")]} on={editable} />
          </Button>
          {editable ? (
            <Button
              disabled={saving || (changes.length === 0 && !invalid) || (tried && invalid)}
              onClick={() => void save()}
            >
              <SwapLabel labels={[t("prices.save"), t("prices.saving")]} on={saving} />
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
