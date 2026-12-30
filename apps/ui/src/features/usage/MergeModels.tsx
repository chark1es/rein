import { useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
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
import { sameIds, trimModelId } from "@/lib/model-id";
import { fold } from "@/lib/palette";
import { isImeKey } from "@/lib/softwareKeyboard";
import { pushToast } from "@/lib/toast";
import { changeMerges } from "./ModelControls";
import { type ModelMerges, mergedRows, rowMembers, type SeenRows } from "./usageStore";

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
  const singles = new Set(models.map((model) => trimModelId(model)));
  if (own.startsWith("model:")) singles.add(trimModelId(target.row));
  for (const model of singles) {
    if (!model || inRow.has(model) || rows.has(model) || model === "unknown") continue;
    entries.push({ key: `model:${model}`, name: model, members: [model] });
  }
  return entries.sort((a, b) => a.name.localeCompare(b.name));
}

/** An entry's name from its key (`row:Opus`, `model:gpt-6`). */
function entryName(key: string): string {
  return key.slice(key.indexOf(":") + 1);
}

/** The members of the dialog's own row, trimmed and sorted, as its entry lists them. */
function targetMembers(target: MergeTarget): string[] {
  return target.members && target.members.length > 1
    ? target.members.map((model) => trimModelId(model)).sort()
    : [trimModelId(target.row)];
}

function targetKey(target: MergeTarget): string {
  const row = trimModelId(target.row);
  return target.members && target.members.length > 1 ? `row:${row}` : `model:${row}`;
}

/**
 * What the dialog's row looks like in `merged`: a merged row's members, or
 * the row a single model is in (none when on its own). It changing while the
 * dialog is open means the row changed since it was shown.
 */
function targetShape(merged: ModelMerges | undefined, target: MergeTarget): string[] {
  if (target.members && target.members.length > 1) {
    return rowMembers(merged, target.row);
  }
  // An own entry only: a model named "__proto__" must not read the prototype.
  const model = trimModelId(target.row);
  const row = merged !== undefined && Object.hasOwn(merged, model) ? merged[model] : undefined;
  return row === undefined ? [] : [row];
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
  ran,
  merged,
  generation,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  target: MergeTarget | null;
  mode: "merge" | "rename";
  /** Every model id to offer, besides the ones already merged. */
  models: readonly string[];
  /** The ids (trimmed) that have ledger rows: the ones the daemon joins to a row named after them. */
  ran: ReadonlySet<string>;
  /** The merges the rows on screen were built from. */
  merged: ModelMerges | undefined;
  /** The client those rows were read through; the change goes nowhere else. */
  generation: number;
}) {
  const { t } = useTranslation("usage");
  // Each checked entry, pinned to the members it had when it was checked:
  // Merge sends those, never members a later report added out of view.
  const [checked, setChecked] = useState<ReadonlyMap<string, readonly string[]>>(new Map());
  // Checked entries that changed while the dialog was open, by key; they
  // were unchecked and the person is asked to check them again.
  const [invalid, setInvalid] = useState<readonly string[]>([]);
  const [filter, setFilter] = useState("");
  const [name, setName] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);
  // The daemon refused because a row changed since it was shown.
  const [stale, setStale] = useState(false);
  // The row as it was when the dialog opened.
  const opened = useRef<readonly string[]>([]);
  // Counts openings: a save answers only the opening that sent it, so a slow
  // one never closes (or marks) a dialog opened again since.
  const opening = useRef(0);
  const listId = useId();
  const nameId = useId();
  const hintId = useId();
  const reasonId = useId();
  const changedId = useId();

  // Each opening starts from the row it was opened from.
  useEffect(() => {
    if (!open || !target) return;
    opening.current += 1;
    setChecked(new Map([[targetKey(target), targetMembers(target)]]));
    setInvalid([]);
    setFilter("");
    setName(trimModelId(target.row));
    setSaving(false);
    setError(null);
    setStale(false);
    opened.current =
      target.members && target.members.length > 1
        ? target.members.map((model) => trimModelId(model)).sort()
        : [];
    // Only when it opens: a later report says how the row changed.
  }, [open, target]);

  // The row changed since it was shown while the dialog was open (a newer
  // report arrived): what the person chose from is gone, so the dialog
  // closes and says so instead of saving over it.
  useEffect(() => {
    if (!open || !target || saving) return;
    if (sameIds(targetShape(merged, target), opened.current)) return;
    onOpenChange(false);
    pushToast({ title: i18n.t("usage:merge.changedSince") });
  }, [open, target, merged, saving, onOpenChange]);

  const entries = useMemo(
    () => (target ? mergeEntries(models, merged, target) : []),
    [models, merged, target],
  );

  // A checked entry whose members changed (or that went away) while the
  // dialog was open, even filtered out of view, is unchecked and named, so
  // Merge never sends a model the person did not see in it. The dialog's
  // own row changing closes the dialog instead (above).
  useEffect(() => {
    if (!open || !target || saving) return;
    const own = targetKey(target);
    const stale: string[] = [];
    for (const [key, pinned] of checked) {
      if (key === own) continue;
      const live = entries.find((entry) => entry.key === key);
      if (!live || !sameIds(live.members, pinned)) stale.push(key);
    }
    if (stale.length === 0) return;
    setChecked((current) => {
      const next = new Map(current);
      for (const key of stale) next.delete(key);
      return next;
    });
    setInvalid((current) => [...new Set([...current, ...stale])]);
  }, [open, target, saving, entries, checked]);
  const needle = fold(filter.trim());
  const shown = needle
    ? entries.filter(
        (entry) =>
          fold(entry.name).includes(needle) ||
          entry.members.some((model) => fold(model).includes(needle)),
      )
    : entries;
  // Distinct models, not entries: one merged row already holds several.
  // Members as they were when each entry was checked.
  const picked = new Set([...checked.values()].flat());
  const trimmed = trimModelId(name);
  const targetRow = target ? trimModelId(target.row) : "";
  // A name to pick from: every id and row name among the chosen ones.
  const suggestions = [
    ...new Set([...checked].flatMap(([key, members]) => [entryName(key), ...members])),
  ].sort();
  // A rename moves the row's members as they are now, not as they were.
  const members = target ? rowMembers(merged, target.row) : [];
  // Another row already has the name a rename asks for: that would join the
  // two rows, which is Merge with…, not a rename.
  const nameTaken = mode === "rename" && trimmed !== targetRow && mergedRows(merged).has(trimmed);
  // A merge into a row that already exists lands among that row's members,
  // so the row must be checked (and so pinned to what the person saw);
  // otherwise members a refresh added would join unseen.
  const destinationUnchecked =
    mode === "merge" &&
    trimmed !== "" &&
    mergedRows(merged).has(trimmed) &&
    !checked.has(`row:${trimmed}`);
  // Merge changes something only when a picked model ends up in another row
  // than the one it is in (as each entry was checked).
  const changesSomething = [...checked].some(([key, pinned]) => {
    const now = key.startsWith("row:") ? entryName(key) : null;
    return now !== trimmed && pinned.length > 0;
  });
  // The row the name points at was checked, then changed or went away while
  // the dialog was open: until it is checked again or the name changes, a
  // merge would land somewhere other than the row the person picked.
  const destinationGone = mode === "merge" && invalid.includes(`row:${trimmed}`);
  const ready =
    mode === "merge"
      ? picked.size >= 2 &&
        trimmed !== "" &&
        changesSomething &&
        !destinationUnchecked &&
        !destinationGone
      : members.length > 1 && trimmed !== "" && trimmed !== targetRow && !nameTaken;

  // The visible reason Merge or Save is off, if one applies.
  const reason = error
    ? null
    : nameTaken
      ? t("merge.nameTaken", { name: trimmed })
      : destinationUnchecked
        ? t("merge.checkDestination", { name: trimmed })
        : mode === "merge" && picked.size < 2
          ? t("merge.pickTwo")
          : mode === "merge" && !changesSomething && trimmed !== ""
            ? t("merge.nothingToChange")
            : null;

  const toggle = (entry: MergeEntry, on: boolean) => {
    // Only this entry is settled by touching it: another changed row (the
    // destination above all) stays flagged until it is checked again itself.
    setInvalid((current) => current.filter((key) => key !== entry.key));
    setChecked((current) => {
      const next = new Map(current);
      if (on) next.set(entry.key, entry.members);
      else next.delete(entry.key);
      return next;
    });
  };

  const submit = async () => {
    if (!ready || saving || !target) return;
    const ids = new Set(mode === "merge" ? picked : members);
    // A model on its own that ran under the row's name joins it (the
    // daemon's rule, which counts ledger rows only); the change names it, as
    // a conditional change must. One with only a price or a hidden setting
    // never ran, so it joins only when picked.
    if (ran.has(trimmed) && entries.some((entry) => entry.key === `model:${trimmed}`)) {
      ids.add(trimmed);
    }
    // Own entries throughout, so a row or model named "__proto__" is a key
    // like any other.
    const changes = Object.fromEntries([...ids].map((model) => [model, trimmed]));
    // The condition: every row this change is built from, with the members
    // the person saw in it (pinned when checked), and the row it lands in. An
    // existing destination is one of the checked rows (Merge waits for it);
    // a new one was seen absent, so a row created meanwhile conflicts.
    const pinnedRows: Array<[string, string[]]> =
      mode === "merge"
        ? [...checked]
            .filter(([key]) => key.startsWith("row:"))
            .map(([key, pinned]) => [entryName(key), [...pinned]])
        : [[targetRow, members]];
    const lands: Array<[string, string[]]> = pinnedRows.some(([row]) => row === trimmed)
      ? []
      : [[trimmed, []]];
    const seen: SeenRows = Object.fromEntries([...pinnedRows, ...lands]);
    setSaving(true);
    setError(null);
    setStale(false);
    // Both offer Undo: exactly what the daemon says changed, as a merge does.
    const done = i18n.t(mode === "merge" ? "usage:merge.merged" : "usage:merge.renamed", {
      row: trimmed,
    });
    const sentFrom = opening.current;
    const result = await changeMerges(changes, done, {
      inline: true,
      generation,
      seenRows: seen,
    });
    // Dismissed and opened again meanwhile: this answer (and its toast, sent
    // above) is the earlier dialog's; the one open now is left alone.
    if (sentFrom !== opening.current) return;
    setSaving(false);
    if (result.ok) onOpenChange(false);
    else if (result.error) {
      setError(result.error);
      setStale(result.changedSince === true);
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
          if (event.key === "Enter" && !isImeKey(event)) {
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
                            onCheckedChange={(next) => toggle(entry, next === true)}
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
          {invalid.length > 0 ? (
            <p id={changedId} className="m-0 text-xs text-destructive" role="alert">
              {t("merge.entryChanged", { row: formatList(invalid.map(entryName)) })}
            </p>
          ) : null}
          {error ? (
            <p className="m-0 text-xs text-destructive" role="alert">
              {stale ? t("merge.changedSince") : errorWords(error).message}
            </p>
          ) : null}
          {/* Why the button is off, announced politely as it changes. */}
          <div
            id={reasonId}
            role="status"
            aria-live="polite"
            className={reason ? undefined : "sr-only"}
          >
            {reason ? <p className="q-faint m-0 text-xs">{reason}</p> : null}
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            {t("merge.cancel")}
          </Button>
          <Button
            disabled={!ready || saving}
            aria-describedby={
              [reason ? reasonId : null, destinationGone ? changedId : null]
                .filter(Boolean)
                .join(" ") || undefined
            }
            onClick={() => void submit()}
          >
            <SwapLabel
              labels={
                mode === "merge"
                  ? [t("merge.submit"), t("merge.submitting")]
                  : [t("merge.save"), t("merge.saving")]
              }
              on={saving}
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
