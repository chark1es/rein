import { useEffect, useId, useMemo, useRef, useState } from "react";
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
import type { ProtoError } from "@/gen";
import { errorWords } from "@/lib/client/errors";
import { formatList, i18n } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";

import { changeMerges } from "./ModelControls";
import { type ModelMerges, mergedRows, rowMembers, seenRows } from "./usageStore";

/** One choice in the merge list: a model on its own, or a row already merged. */
export type MergeEntry = { key: string; name: string; members: string[] };

/** The row a dialog was opened from, with its members when it is merged. */
export type MergeTarget = { row: string; members: readonly string[] | null };

/**
 * What the merge dialog lists: every model it knows, with the models already
 * merged shown once, as their row. Membership comes from one map, the one
 * the rows on screen were built from, so no model is offered twice. `unknown`
 * (turns with no model) is never offered. The row it was opened from is
 * always listed.
 */
export function mergeEntries(
  models: readonly string[],
  merged: ModelMerges | undefined,
  target: MergeTarget,
): MergeEntry[] {
  const rows = mergedRows(merged);
  const inRow = new Set([...rows.values()].flat());
  const entries: MergeEntry[] = [...rows].map(([row, members]) => ({
    key: `row:${row}`,
    name: row,
    members,
  }));
  // Ids as the daemon keeps them, trimmed: " a " and "a" are one model.
  const own = targetKey(target);
  const singles = new Set(models.map((model) => model.trim()));
  if (own.startsWith("model:")) singles.add(target.row.trim());
  for (const model of singles) {
    if (!model || inRow.has(model) || rows.has(model) || model === "unknown") continue;
    entries.push({ key: `model:${model}`, name: model, members: [model] });
  }
  return entries.sort((a, b) => a.name.localeCompare(b.name));
}

function targetKey(target: MergeTarget): string {
  const row = target.row.trim();
  return target.members && target.members.length > 1 ? `row:${row}` : `model:${row}`;
}

/**
 * What the dialog's row looks like in `merged`: a merged row's members, or
 * the row a single model is in (none when on its own). It changing while the
 * dialog is open means another device changed the row.
 */
function targetShape(merged: ModelMerges | undefined, target: MergeTarget): string {
  if (target.members && target.members.length > 1) {
    return rowMembers(merged, target.row).join("\n");
  }
  return merged?.[target.row.trim()] ?? "";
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
  models,
  merged,
  generation,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  target: MergeTarget | null;
  mode: "merge" | "rename";
  /** Every model id to offer, besides the ones already merged. */
  models: readonly string[];
  /** The merges the rows on screen were built from. */
  merged: ModelMerges | undefined;
  /** The client those rows were read through; the change goes nowhere else. */
  generation: number;
}) {
  const { t } = useTranslation("usage");
  const [checked, setChecked] = useState<ReadonlySet<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [name, setName] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);
  // The daemon refused because a row changed on another device.
  const [stale, setStale] = useState(false);
  // The row as it was when the dialog opened.
  const opened = useRef("");
  const listId = useId();
  const nameId = useId();
  const hintId = useId();

  // Each opening starts from the row it was opened from.
  useEffect(() => {
    if (!open || !target) return;
    setChecked(new Set([targetKey(target)]));
    setFilter("");
    setName(target.row.trim());
    setSaving(false);
    setError(null);
    setStale(false);
    opened.current =
      target.members && target.members.length > 1
        ? target.members
            .map((model) => model.trim())
            .sort()
            .join("\n")
        : "";
    // Only when it opens: a later report says how the row changed.
  }, [open, target]);

  // The row changed on another device while the dialog was open (a newer
  // report arrived): what the person chose from is gone, so the dialog
  // closes and says so instead of saving over it.
  useEffect(() => {
    if (!open || !target || saving) return;
    if (targetShape(merged, target) === opened.current) return;
    onOpenChange(false);
    pushToast({ title: i18n.t("usage:merge.changedElsewhere") });
  }, [open, target, merged, saving, onOpenChange]);

  const entries = useMemo(
    () => (target ? mergeEntries(models, merged, target) : []),
    [models, merged, target],
  );
  const needle = filter.trim().toLowerCase();
  const shown = needle
    ? entries.filter(
        (entry) =>
          entry.name.toLowerCase().includes(needle) ||
          entry.members.some((model) => model.toLowerCase().includes(needle)),
      )
    : entries;
  const selected = entries.filter((entry) => checked.has(entry.key));
  // Distinct models, not entries: one merged row already holds several.
  const picked = new Set(selected.flatMap((entry) => entry.members));
  const trimmed = name.trim();
  // A name to pick from: every id and row name among the chosen ones.
  const suggestions = [
    ...new Set(selected.flatMap((entry) => [entry.name, ...entry.members])),
  ].sort();
  // A rename moves the row's members as they are now, not as they were.
  const members = target ? rowMembers(merged, target.row) : [];
  const ready =
    mode === "merge"
      ? picked.size >= 2 && trimmed !== ""
      : members.length > 1 && trimmed !== "" && trimmed !== target?.row.trim();

  const toggle = (key: string, on: boolean) =>
    setChecked((current) => {
      const next = new Set(current);
      if (on) next.add(key);
      else next.delete(key);
      return next;
    });

  const submit = async () => {
    if (!ready || saving || !target) return;
    const ids = mode === "merge" ? [...picked] : members;
    const changes = Object.fromEntries(ids.map((model) => [model, trimmed]));
    // The condition: every row this change is built from, as it is shown
    // now, and the row it lands in (none yet, or one that already exists).
    const rows =
      mode === "merge"
        ? selected.filter((entry) => entry.key.startsWith("row:")).map((entry) => entry.name)
        : [target.row];
    setSaving(true);
    setError(null);
    setStale(false);
    const done = mode === "merge" ? i18n.t("usage:merge.merged", { row: trimmed }) : null;
    const result = await changeMerges(changes, done, {
      inline: true,
      generation,
      seenRows: seenRows(merged, [...rows, trimmed]),
    });
    setSaving(false);
    if (result.ok) onOpenChange(false);
    else if (result.error) {
      setError(result.error);
      setStale(result.changedElsewhere === true);
    }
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
              {stale ? t("merge.changedElsewhere") : errorWords(error).message}
            </p>
          ) : mode === "merge" && picked.size < 2 ? (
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
