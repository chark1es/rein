import { useEffect, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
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
import type { ProtoError, UsagePrices } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { formatList, i18n } from "@/lib/i18n";

import { changeMerges } from "./ModelControls";
import { mergedRows, useUsage } from "./usageStore";

/** One choice in the merge list: a model on its own, or a row already merged. */
export type MergeEntry = { key: string; name: string; members: string[] };

/** The row a dialog was opened from, with its members when it is merged. */
export type MergeTarget = { row: string; members: readonly string[] | null };

/**
 * What the merge dialog lists: every model the daemon knows, with the models
 * already merged shown once, as their row. `unknown` (turns with no model) is
 * never offered. The row it was opened from is always listed, even when it
 * ran after the prices were read.
 */
export function mergeEntries(prices: UsagePrices | null, target: MergeTarget): MergeEntry[] {
  const rows = mergedRows(prices?.merged);
  const inRow = new Set([...rows.values()].flat());
  const entries: MergeEntry[] = [...rows].map(([row, members]) => ({
    key: `row:${row}`,
    name: row,
    members,
  }));
  for (const { model } of prices?.models ?? []) {
    if (inRow.has(model) || model === "unknown") continue;
    entries.push({ key: `model:${model}`, name: model, members: [model] });
  }
  const own = targetKey(target);
  if (!entries.some((entry) => entry.key === own)) {
    const members = target.members && target.members.length > 1 ? [...target.members] : null;
    entries.push({ key: own, name: target.row, members: members ?? [target.row] });
  }
  return entries.sort((a, b) => a.name.localeCompare(b.name));
}

function targetKey(target: MergeTarget): string {
  return target.members && target.members.length > 1 ? `row:${target.row}` : `model:${target.row}`;
}

/**
 * Merges the row it was opened from with other models (`mode: "merge"`), or
 * renames a merged row (`mode: "rename"`). The row is named after one of its
 * ids or a name the person types. Totals and prices never change.
 */
export function MergeModelsDialog({
  open,
  onOpenChange,
  target,
  mode,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  target: MergeTarget | null;
  mode: "merge" | "rename";
}) {
  const { t } = useTranslation("usage");
  const prices = useUsage((state) => state.prices);
  const [checked, setChecked] = useState<ReadonlySet<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [name, setName] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);
  const listId = useId();
  const nameId = useId();
  const hintId = useId();

  // Each opening starts from the row it was opened from.
  useEffect(() => {
    if (!open || !target) return;
    setChecked(new Set([targetKey(target)]));
    setFilter("");
    setName(target.row);
    setSaving(false);
    setError(null);
  }, [open, target]);

  const entries = useMemo(() => (target ? mergeEntries(prices, target) : []), [prices, target]);
  const needle = filter.trim().toLowerCase();
  const shown = needle
    ? entries.filter(
        (entry) =>
          entry.name.toLowerCase().includes(needle) ||
          entry.members.some((model) => model.toLowerCase().includes(needle)),
      )
    : entries;
  const selected = entries.filter((entry) => checked.has(entry.key));
  const trimmed = name.trim();
  // A name to pick from: every id and row name among the chosen ones.
  const suggestions = [
    ...new Set(selected.flatMap((entry) => [entry.name, ...entry.members])),
  ].sort();
  const members = target?.members && target.members.length > 1 ? target.members : null;
  const ready =
    mode === "merge"
      ? selected.length >= 2 && trimmed !== ""
      : members !== null && trimmed !== "" && trimmed !== target?.row;

  const toggle = (key: string, on: boolean) =>
    setChecked((current) => {
      const next = new Set(current);
      if (on) next.add(key);
      else next.delete(key);
      return next;
    });

  const submit = async () => {
    if (!ready || saving || !target) return;
    const ids =
      mode === "merge" ? selected.flatMap((entry) => entry.members) : [...(members ?? [])];
    const changes = Object.fromEntries(ids.map((model) => [model, trimmed]));
    setSaving(true);
    setError(null);
    const done = mode === "merge" ? i18n.t("usage:merge.merged", { row: trimmed }) : null;
    const result = await changeMerges(changes, done, { inline: true });
    setSaving(false);
    if (result.ok) onOpenChange(false);
    else if (result.error) setError(result.error);
  };

  const nameField = (
    <div className="q-merge-name">
      <label htmlFor={nameId} className="q-merge-label">
        {t("merge.name")}
      </label>
      <Input
        id={nameId}
        value={name}
        list={listId}
        autoComplete="off"
        spellCheck={false}
        disabled={saving}
        aria-describedby={hintId}
        className="q-mono"
        onChange={(event) => setName(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            void submit();
          }
        }}
      />
      <datalist id={listId}>
        {suggestions.map((model) => (
          <option key={model} value={model} />
        ))}
      </datalist>
      <p id={hintId} className="q-faint m-0 text-xs">
        {t("merge.nameHint")}
      </p>
    </div>
  );

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>{mode === "merge" ? t("merge.title") : t("merge.renameTitle")}</DialogTitle>
          <DialogDescription>
            {mode === "merge" ? t("merge.description") : t("merge.renameDescription")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {mode === "merge" ? (
            <>
              <Input
                value={filter}
                type="search"
                aria-label={t("merge.filter")}
                placeholder={t("merge.filter")}
                autoComplete="off"
                spellCheck={false}
                disabled={saving}
                onChange={(event) => setFilter(event.target.value)}
              />
              <ul className="q-merge-list" aria-label={t("merge.models")}>
                {shown.length === 0 ? (
                  <li className="q-faint q-merge-empty">{t("merge.noMatch")}</li>
                ) : (
                  shown.map((entry, index) => {
                    const merged = entry.members.length > 1;
                    const boxId = `${listId}-entry-${index}`;
                    return (
                      <li key={entry.key}>
                        <label
                          htmlFor={boxId}
                          className="q-merge-item"
                          title={merged ? formatList(entry.members, "unit") : entry.name}
                        >
                          <Checkbox
                            id={boxId}
                            checked={checked.has(entry.key)}
                            disabled={saving}
                            aria-label={entry.name}
                            onCheckedChange={(next) => toggle(entry.key, next === true)}
                          />
                          <span className="q-mono q-merge-id">{entry.name}</span>
                          {merged ? (
                            <span className="q-faint q-merge-count">
                              <span aria-hidden>·</span>{" "}
                              {t("merge.count", { count: entry.members.length })}
                            </span>
                          ) : null}
                        </label>
                      </li>
                    );
                  })
                )}
              </ul>
            </>
          ) : null}
          {nameField}
          {error ? (
            <p className="m-0 text-xs text-destructive" role="alert">
              {errorWords(error).message}
            </p>
          ) : mode === "merge" && selected.length < 2 ? (
            <p className="q-faint m-0 text-xs">{t("merge.pickTwo")}</p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="secondary" onClick={() => onOpenChange(false)}>
            {t("merge.cancel")}
          </Button>
          <Button disabled={!ready || saving} onClick={() => void submit()}>
            {mode === "merge"
              ? saving
                ? t("merge.submitting")
                : t("merge.submit")
              : saving
                ? t("merge.saving")
                : t("merge.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
