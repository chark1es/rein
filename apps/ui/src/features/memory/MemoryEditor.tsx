import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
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
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import type { Memory, MemoryCategory, MemoryScopeInput, ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { categoryLabel, scopeLabel } from "./labels";
import { createMemory, reviewMemory, updateMemory, useMemory } from "./store";

const TITLE_MAX = 120;
const BODY_MAX_BYTES = 4096;

/** Which categories a place can hold (the daemon checks the same rule). */
function categoriesFor(where: string): MemoryCategory[] {
  if (where === "global" || where === "machine") return ["personal", "experiential"];
  if (where.startsWith("project:")) return ["project", "experiential"];
  return ["working"];
}

function scopeInput(where: string): MemoryScopeInput {
  if (where === "global") return { kind: "global" };
  if (where === "machine") return { kind: "machine" };
  return { kind: "project", key: where.slice("project:".length) };
}

/**
 * Writes or edits one memory. A new memory picks where it is visible and
 * what kind it is; an existing one keeps its place. `review` edits a
 * suggestion and accepts it in one step. A suggested change to another
 * memory carries only a title and a body, so its review offers only those:
 * a kind picked there would have nowhere to go.
 */
export function MemoryEditor({
  open,
  onClose,
  memory,
  review = false,
  onSaved,
}: {
  open: boolean;
  onClose: () => void;
  memory?: Memory;
  review?: boolean;
  onSaved?: (memory: Memory | null) => void;
}) {
  const { t } = useTranslation(["memory", "common"]);
  const projects = useMemory((state) => state.settings?.projects ?? []);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [where, setWhere] = useState("global");
  const [category, setCategory] = useState<MemoryCategory>("personal");
  const [pinned, setPinned] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);

  useEffect(() => {
    if (!open) return;
    setTitle(memory?.title ?? "");
    setBody(memory?.body ?? "");
    setWhere("global");
    setCategory(memory?.category ?? "personal");
    setPinned(false);
    setError(null);
    setBusy(false);
  }, [open, memory]);

  const places = useMemo(
    () => [
      { value: "global", label: t("editor.where.global"), hint: t("editor.where.globalHint") },
      ...projects
        .filter((project) => !project.excluded)
        .map((project) => ({
          value: `project:${project.key}`,
          label: project.display_name,
          hint: project.last_path,
        })),
      { value: "machine", label: t("editor.where.machine"), hint: t("editor.where.machineHint") },
    ],
    [projects, t],
  );
  const allowed = memory
    ? categoriesFor(
        memory.scope.kind === "project"
          ? `project:${memory.scope.id}`
          : memory.scope.kind === "thread"
            ? "thread"
            : memory.scope.kind,
      )
    : categoriesFor(where);
  const bytes = new TextEncoder().encode(body).length;
  const tooLong = bytes > BODY_MAX_BYTES;
  const valid = title.trim().length > 0 && !tooLong;
  const proposesChange = review && memory?.proposal?.kind === "update";

  const submit = async () => {
    if (!valid || busy) return;
    setBusy(true);
    setError(null);
    try {
      let saved: Memory | null;
      if (!memory) {
        saved = await createMemory({
          title,
          body,
          category: allowed.includes(category) ? category : (allowed[0] ?? "personal"),
          scope: scopeInput(where),
          tags: [],
          pinned,
          importance: null,
        });
      } else if (review) {
        saved = await reviewMemory(memory.id, {
          decision: "edit",
          patch: {
            title: proposesChange && title === memory.title ? null : title,
            body: proposesChange && body === memory.body ? null : body,
            category: proposesChange || category === memory.category ? null : category,
            tags: null,
            importance: null,
            priority: null,
            verification: null,
          },
        });
      } else {
        saved = await updateMemory(
          memory.id,
          {
            title: title === memory.title ? null : title,
            body: body === memory.body ? null : body,
            category: category === memory.category ? null : category,
            tags: null,
            importance: null,
            priority: null,
            verification: null,
          },
          memory.revision,
        );
      }
      onSaved?.(saved);
      onClose();
    } catch (caught) {
      setError(toProtoError(caught));
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {memory
              ? review
                ? t("editor.reviewTitle")
                : t("editor.editTitle")
              : t("editor.newTitle")}
          </DialogTitle>
          <DialogDescription>
            {memory ? scopeLabel(t, memory) : t("editor.description")}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <form
            className="grid gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            <div className="flex flex-col gap-1">
              <label htmlFor="memory-title" className="q-mem-label">
                <span>{t("editor.title")}</span>
                <span className="q-num">
                  {formatNumber(title.length)}/{formatNumber(TITLE_MAX)}
                </span>
              </label>
              <Input
                id="memory-title"
                value={title}
                maxLength={TITLE_MAX}
                autoComplete="off"
                placeholder={t("editor.titlePlaceholder")}
                onChange={(event) => setTitle(event.target.value)}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="memory-body" className="q-mem-label">
                <span>{t("editor.body")}</span>
                <span className={tooLong ? "q-danger q-num" : "q-num"}>
                  {t("editor.bytes", {
                    used: formatNumber(bytes),
                    max: formatNumber(BODY_MAX_BYTES),
                  })}
                </span>
              </label>
              <Textarea
                id="memory-body"
                value={body}
                rows={6}
                placeholder={t("editor.bodyPlaceholder")}
                aria-invalid={tooLong || undefined}
                onChange={(event) => setBody(event.target.value)}
              />
            </div>
            <div className="grid gap-3 sm:grid-cols-2">
              {memory ? null : (
                <div className="flex flex-col gap-1">
                  <span className="q-mem-label">{t("editor.whereLabel")}</span>
                  <ChipSelect
                    block
                    label={t("editor.whereLabel")}
                    value={where}
                    options={places}
                    onChange={(next) => {
                      setWhere(next);
                      const kinds = categoriesFor(next);
                      if (!kinds.includes(category)) setCategory(kinds[0] ?? "personal");
                    }}
                  />
                </div>
              )}
              {proposesChange ? null : (
                <div className="flex flex-col gap-1">
                  <span className="q-mem-label">{t("editor.kind")}</span>
                  <ChipSelect<MemoryCategory>
                    block
                    label={t("editor.kind")}
                    value={allowed.includes(category) ? category : (allowed[0] ?? "personal")}
                    options={allowed.map((value) => ({ value, label: categoryLabel(t, value) }))}
                    onChange={setCategory}
                  />
                </div>
              )}
            </div>
            {memory ? null : (
              <div className="q-mem-pin">
                <span className="txt">
                  <span className="pt">{t("editor.pin")}</span>
                  <span className="ps">{t("editor.pinHint")}</span>
                </span>
                <Switch
                  checked={pinned}
                  aria-label={t("editor.pin")}
                  onCheckedChange={() => setPinned(!pinned)}
                />
              </div>
            )}
            {proposesChange ? <p className="q-mem-fine">{t("editor.reviewUpdateNote")}</p> : null}
            <p className="q-mem-fine">{t("editor.secretsNote")}</p>
            {error ? (
              <div className="q-banner err" role="alert">
                {errorWords(error).message}
              </div>
            ) : null}
            <button type="submit" hidden aria-hidden tabIndex={-1} />
          </form>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button
            onClick={() => void submit()}
            disabled={!valid || busy}
            aria-busy={busy || undefined}
          >
            {review ? t("editor.acceptEdited") : memory ? t("common:save") : t("editor.create")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
