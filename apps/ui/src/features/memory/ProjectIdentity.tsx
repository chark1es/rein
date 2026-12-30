import "@/styles/memory.css";
import { XIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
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
import type {
  Memory,
  MemoryProject,
  MemoryProjectAction,
  MemoryProjectHint,
  ProtoError,
} from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatNumber } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";
import { applyProjectAction, loadProjectNotes } from "./changes";
import { useMemory, useMemoryCanWrite, useMemoryProjects } from "./store";

/**
 * Project identity on the Memory page (ADR-247): the suggestions rein makes
 * when a project's notes may belong together or apart, and "Move notes…".
 * Nothing here happens by itself; every change is the person's.
 */

/** A repository project is named by its remote, else by its folder. */
export function projectLabel(project: MemoryProject | undefined, key: string): string {
  if (!project) return key;
  return project.identity?.remotes[0] ?? project.display_name;
}

const NO_HINTS: MemoryProjectHint[] = [];

function useHints(): MemoryProjectHint[] {
  return useMemory((state) => state.settings?.hints ?? NO_HINTS);
}

/** The action a hint's button takes. */
function hintAction(hint: MemoryProjectHint): MemoryProjectAction {
  switch (hint.kind) {
    case "merge":
      return { action: "merge", from: hint.subject, into: hint.target };
    case "split":
      return { action: "split_fork", project_id: hint.subject, remote: hint.target };
    case "link":
      // A machine-local key is linked; a repository project is merged.
      return hint.subject.startsWith("path:")
        ? { action: "link", anchor: hint.subject, project_id: hint.target }
        : { action: "merge", from: hint.subject, into: hint.target };
  }
}

/** The suggestions, one quiet row each. Shown only where memory can change. */
export function ProjectSuggestions() {
  const { t } = useTranslation("memory");
  const hints = useHints();
  const projects = useMemoryProjects();
  const canWrite = useMemoryCanWrite();
  const editable = useMemory((state) => state.settings?.editable === true);
  const busy = useMemory((state) => Boolean(state.pending["project-identity"]));
  if (!canWrite || hints.length === 0) return null;
  const label = (key: string) =>
    projectLabel(
      projects.find((project) => project.key === key),
      key,
    );
  const run = async (action: MemoryProjectAction, done?: string) => {
    try {
      await applyProjectAction(action);
      if (done) pushToast({ title: done, variant: "success" });
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    }
  };
  return (
    <ul className="q-mem-hints" aria-label={t("projects.suggestions")}>
      {hints.map((hint) => {
        const subject = label(hint.subject);
        const target = hint.kind === "split" ? hint.target : label(hint.target);
        // Joining or splitting projects is a settings change (admin);
        // dismissing is not.
        const words =
          hint.kind === "merge"
            ? {
                text: t("projects.hint.merge", { subject, target }),
                action: t("projects.merge"),
                done: t("projects.merged", { subject, target }),
              }
            : hint.kind === "link"
              ? {
                  text: t("projects.hint.link", { subject, target }),
                  action: t("projects.linkTo", { target }),
                  done: t("projects.linked", { subject, target }),
                }
              : {
                  // Which remote is the upstream is not known: both are named.
                  text: t("projects.hint.split", {
                    subject,
                    first:
                      projects.find((project) => project.key === hint.subject)?.identity
                        ?.remotes[0] ?? subject,
                    remote: target,
                  }),
                  action: t("projects.split", { remote: target }),
                  done: t("projects.splitDone", { remote: target }),
                };
        return (
          <li key={`${hint.kind}:${hint.subject}:${hint.target}`} className="q-mem-hint">
            <span className="grow">{words.text}</span>
            {editable ? (
              <Button
                variant="secondary"
                size="sm"
                disabled={busy}
                onClick={() => void run(hintAction(hint), words.done)}
              >
                {words.action}
              </Button>
            ) : null}
            <Button
              variant="ghost"
              size="icon-sm"
              disabled={busy}
              aria-label={t("projects.dismiss")}
              onClick={() => void run({ action: "dismiss_hint", hint })}
            >
              <XIcon strokeWidth={1.5} aria-hidden />
            </Button>
          </li>
        );
      })}
    </ul>
  );
}

/**
 * "Move notes…": every note of one project, or the ones picked, go to
 * another. A note the target already holds is not copied twice, and one
 * deleted there stays deleted (the daemon's write path decides).
 */
export function MoveNotesDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation(["memory", "common"]);
  const projects = useMemoryProjects();
  const busy = useMemory((state) => Boolean(state.pending["project-identity"]));
  const sources = useMemo(() => projects.filter((project) => project.memory_count > 0), [projects]);
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [notes, setNotes] = useState<Memory[] | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [error, setError] = useState<ProtoError | null>(null);

  useEffect(() => {
    if (!open) return;
    setError(null);
    setFrom((current) => current || sources[0]?.key || "");
  }, [open, sources]);

  useEffect(() => {
    if (!open || !from) {
      setNotes(null);
      return;
    }
    let live = true;
    setNotes(null);
    loadProjectNotes(from, () => !live)
      .then((loaded) => {
        if (!live) return;
        setNotes(loaded);
        setPicked(new Set(loaded.map((memory) => memory.id)));
      })
      .catch((caught) => {
        if (live) setError(toProtoError(caught));
      });
    return () => {
      live = false;
    };
  }, [open, from]);

  const targets = projects.filter((project) => project.key !== from);
  useEffect(() => {
    if (!targets.some((project) => project.key === to)) setTo(targets[0]?.key ?? "");
  }, [targets, to]);

  const option = (project: MemoryProject) => ({
    value: project.key,
    label: projectLabel(project, project.key),
    ...(project.last_path ? { hint: project.last_path } : {}),
  });
  const all = notes !== null && picked.size === notes.length;

  const submit = async () => {
    if (!from || !to || picked.size === 0) return;
    setError(null);
    try {
      const outcome = await applyProjectAction({
        action: "move_notes",
        from,
        to,
        ids: all ? null : [...picked],
      });
      pushToast({
        title:
          outcome.merged + outcome.skipped > 0
            ? t("projects.move.doneWithKept", {
                moved: t("projects.move.notes", { count: outcome.moved }),
                kept: formatNumber(outcome.merged + outcome.skipped),
              })
            : t("projects.move.done", { count: outcome.moved }),
        variant: "success",
      });
      onClose();
    } catch (caught) {
      setError(toProtoError(caught));
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("projects.move.title")}</DialogTitle>
          <DialogDescription>{t("projects.move.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {sources.length === 0 || projects.length < 2 ? (
            <p className="q-mem-fine">{t("projects.move.nothing")}</p>
          ) : (
            <div className="grid gap-3">
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="flex flex-col gap-1">
                  <span className="q-mem-label">{t("projects.move.from")}</span>
                  <ChipSelect
                    block
                    label={t("projects.move.from")}
                    value={from}
                    options={sources.map(option)}
                    onChange={setFrom}
                  />
                </div>
                <div className="flex flex-col gap-1">
                  <span className="q-mem-label">{t("projects.move.to")}</span>
                  <ChipSelect
                    block
                    label={t("projects.move.to")}
                    value={to}
                    options={targets.map(option)}
                    onChange={setTo}
                  />
                </div>
              </div>
              {notes === null ? (
                error ? null : (
                  <p className="q-mem-fine">{t("loading")}</p>
                )
              ) : notes.length === 0 ? (
                <p className="q-mem-fine">{t("projects.move.empty")}</p>
              ) : (
                <fieldset className="q-mem-move">
                  <legend className="q-mem-label">
                    <span>{t("projects.move.which")}</span>
                    <button
                      type="button"
                      className="q-link"
                      onClick={() =>
                        setPicked(all ? new Set() : new Set(notes.map((memory) => memory.id)))
                      }
                    >
                      <SwapLabel
                        labels={[t("projects.move.all"), t("projects.move.none")]}
                        on={all}
                      />
                    </button>
                  </legend>
                  <ul>
                    {notes.map((memory) => (
                      <li key={memory.id}>
                        <label htmlFor={`move-note-${memory.id}`}>
                          <Checkbox
                            id={`move-note-${memory.id}`}
                            checked={picked.has(memory.id)}
                            onCheckedChange={(checked) => {
                              const next = new Set(picked);
                              if (checked) next.add(memory.id);
                              else next.delete(memory.id);
                              setPicked(next);
                            }}
                          />
                          <span className="nm">{memory.title}</span>
                        </label>
                      </li>
                    ))}
                  </ul>
                </fieldset>
              )}
            </div>
          )}
          {error ? (
            <div className="q-banner err" role="alert">
              {errorWords(error).message}
            </div>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t("common:cancel")}
          </Button>
          <Button
            disabled={busy || !from || !to || picked.size === 0}
            onClick={() => void submit()}
          >
            {t("projects.move.submit", { count: picked.size })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
