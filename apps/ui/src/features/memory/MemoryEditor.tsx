import "@/styles/memory.css";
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
import type { Memory, MemoryKind, MemoryScopeInput, ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { createMemory, reviewMemory, updateMemory } from "./changes";
import { KINDS, kindLabel, scopeLabel } from "./labels";
import { loadMemory, useMemory, useMemoryProjects } from "./store";

const TITLE_MAX = 120;
const BODY_MAX_BYTES = 4096;

function scopeInput(where: string): MemoryScopeInput {
  if (where === "global") return { kind: "global" };
  return { kind: "project", key: where.slice("project:".length) };
}

/** A new note's first kind: about the person globally, a fact in a project. */
function defaultKind(where: string): MemoryKind {
  return where === "global" ? "preference" : "fact";
}

/**
 * Writes or edits one memory. A new memory picks where it is visible and
 * what kind it is; an existing one keeps its place. `review` edits a
 * suggestion and accepts it in one step. A suggested change to another
 * memory carries only a title and a body, so its review offers only those:
 * a kind picked there would have nowhere to go.
 *
 * `memory` is the note as it was when the editor opened, kept by the caller.
 * The live note is only compared with it: a change or a deletion elsewhere is
 * said, and never touches what the person typed.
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
  memory?: Memory | undefined;
  review?: boolean;
  onSaved?: (memory: Memory | null) => void;
}) {
  const { t } = useTranslation(["memory", "common"]);
  const projects = useMemoryProjects();
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [where, setWhere] = useState("global");
  const [kind, setKind] = useState<MemoryKind>("preference");
  const [pinned, setPinned] = useState(false);
  const [localOnly, setLocalOnly] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ProtoError | null>(null);
  /** A newer revision the person chose to save over. */
  const [accepted, setAccepted] = useState<number | null>(null);
  const current = useMemory((state) => (memory ? state.items[memory.id] : undefined));
  const missing = useMemory((state) => Boolean(memory && state.missing[memory.id]));
  const base = accepted ?? memory?.revision ?? null;
  // This editor's own save changes the note too.
  const gone = missing && !busy;
  const changed = current !== undefined && current.revision !== base && !busy;

  useEffect(() => {
    if (!open) return;
    setAccepted(null);
    setTitle(memory?.title ?? "");
    setBody(memory?.body ?? "");
    setWhere("global");
    setKind(memory?.kind ?? "preference");
    setPinned(false);
    setLocalOnly(false);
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
    ],
    [projects, t],
  );
  const bytes = new TextEncoder().encode(body).length;
  const tooLong = bytes > BODY_MAX_BYTES;
  const valid = title.trim().length > 0 && !tooLong && !gone && !changed;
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
          kind,
          scope: scopeInput(where),
          local_only: localOnly,
          tags: [],
          pinned,
        });
      } else if (review) {
        saved = await reviewMemory(memory.id, {
          decision: "edit",
          patch: {
            title: proposesChange && title === memory.title ? null : title,
            body: proposesChange && body === memory.body ? null : body,
            kind: proposesChange || kind === memory.kind ? null : kind,
            tags: null,
            local_only: null,
          },
        });
      } else {
        saved = await updateMemory(
          memory.id,
          {
            title: title === memory.title ? null : title,
            body: body === memory.body ? null : body,
            kind: kind === memory.kind ? null : kind,
            tags: null,
            local_only: null,
          },
          base,
        );
      }
      onSaved?.(saved);
      onClose();
    } catch (caught) {
      const proto = toProtoError(caught);
      setError(proto);
      setBusy(false);
      // Refused for a change this app has not heard of: read it, and say so.
      if (memory && (proto.code === "conflict" || proto.code === "not_found")) {
        void loadMemory(memory.id).catch(() => undefined);
      }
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
                      setKind(defaultKind(next));
                    }}
                  />
                </div>
              )}
              {proposesChange ? null : (
                <div className="flex flex-col gap-1">
                  <span className="q-mem-label">{t("editor.kind")}</span>
                  <ChipSelect<MemoryKind>
                    block
                    label={t("editor.kind")}
                    value={kind}
                    options={KINDS.map((value) => ({
                      value,
                      label: kindLabel(t, value),
                      hint: t(`kindHint.${value}`),
                    }))}
                    onChange={setKind}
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
            {memory ? null : (
              <div className="q-mem-pin">
                <span className="txt">
                  <span className="pt">{t("editor.localOnly")}</span>
                  <span className="ps">{t("editor.localOnlyHint")}</span>
                </span>
                <Switch
                  checked={localOnly}
                  aria-label={t("editor.localOnly")}
                  onCheckedChange={() => setLocalOnly(!localOnly)}
                />
              </div>
            )}
            {proposesChange ? <p className="q-mem-fine">{t("editor.reviewUpdateNote")}</p> : null}
            <p className="q-mem-fine">{t("editor.secretsNote")}</p>
            {gone ? (
              <div className="q-banner err" role="alert">
                {t("editor.gone")}
              </div>
            ) : changed ? (
              <div className="q-banner wrap" role="alert" style={{ margin: 0 }}>
                <span className="grow">{t("editor.changed")}</span>
                <Button
                  variant="link"
                  onClick={() => {
                    setAccepted(current.revision);
                    setError(null);
                  }}
                >
                  {t("editor.keepMine")}
                </Button>
              </div>
            ) : error ? (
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
