import "@/styles/memory.css";
import "./memoryText.css";

import type { TFunction } from "i18next";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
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
import { externalEditor } from "@/features/instructions/store";
import type {
  MemoryMarkdownApply,
  MemoryMarkdownError,
  MemoryScopeInput,
  ProtoError,
} from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";
import { cn } from "@/lib/utils";

import { loadMemories, useMemoryProjects } from "./store";
import { applyMarkdown, type MarkdownRead, readMarkdown } from "./textStore";

type Confirm = Extract<MemoryMarkdownApply, { status: "confirm" }>;
/** The text as read, with the notes it held and their revisions then. */
type Read = { text: string } & MarkdownRead;

function scopeInput(where: string): MemoryScopeInput {
  if (where === "global") return { kind: "global" };
  return { kind: "project", key: where.slice("project:".length) };
}

/** The credential kinds the daemon names (`SecretKind::code`). */
const SECRET_KINDS = [
  "api_key",
  "authorization_header",
  "private_key",
  "jwt",
  "secret_assignment",
  "url_credentials",
  "random_token",
  "live_value",
] as const;
type SecretKindCode = (typeof SECRET_KINDS)[number];

function isSecretKind(value: string): value is SecretKindCode {
  return (SECRET_KINDS as readonly string[]).includes(value);
}

/** A problem's words: the daemon's code in the active language. */
export function markdownErrorText(t: TFunction<"memory">, error: MemoryMarkdownError): string {
  const detail = error.detail ?? "";
  if (error.code === "invalid") return detail || error.message;
  if (error.code === "secret") {
    const kind = isSecretKind(detail) ? t(`text.secretKind.${detail}`) : detail;
    return t("text.errors.secret", { kind });
  }
  return t(`text.errors.${error.code}`, { detail });
}

/** What an apply did, in one line. */
export function appliedSummary(
  t: TFunction<"memory">,
  result: Extract<MemoryMarkdownApply, { status: "applied" }>,
): string {
  const parts = [
    result.updated > 0 ? t("text.count.updated", { count: result.updated }) : null,
    result.created > 0 ? t("text.count.created", { count: result.created }) : null,
    result.archived > 0 ? t("text.count.archived", { count: result.archived }) : null,
    result.duplicates > 0 ? t("text.count.duplicates", { count: result.duplicates }) : null,
  ].filter((part): part is string => part !== null);
  return parts.length === 0 ? t("text.nothing") : t("text.applied", { summary: formatList(parts) });
}

/**
 * Edit as Markdown (ADR-240, text form): one scope's notes in use as one
 * text, each `##` block one note. Apply changes everything or nothing; any
 * problem keeps the text with its lines marked, and deleting blocks asks
 * before it archives. The desktop can also hand the text to the person's
 * own editor and read it back on Apply.
 */
export function MarkdownEditor({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation(["memory", "common"]);
  const projects = useMemoryProjects();
  const [where, setWhere] = useState("global");
  const [text, setText] = useState("");
  const [read, setRead] = useState<Read | null>(null);
  const [loadError, setLoadError] = useState<ProtoError | null>(null);
  const [errors, setErrors] = useState<MemoryMarkdownError[]>([]);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  const [busy, setBusy] = useState(false);
  const [editingPath, setEditingPath] = useState<string | null>(null);
  const [reloads, setReloads] = useState(0);
  const area = useRef<HTMLTextAreaElement | null>(null);
  const gutter = useRef<HTMLDivElement | null>(null);

  const places = useMemo(
    () => [
      { value: "global", label: t("scope.global"), hint: t("editor.where.globalHint") },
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

  // biome-ignore lint/correctness/useExhaustiveDependencies: `reloads` asks for a fresh read
  useEffect(() => {
    if (!open) return;
    let live = true;
    setRead(null);
    setLoadError(null);
    setErrors([]);
    setConfirm(null);
    readMarkdown(scopeInput(where))
      .then((doc) => {
        if (!live) return;
        setRead({ text: doc.text, ids: doc.ids, revisions: doc.revisions });
        setText(doc.text);
      })
      .catch((error) => live && setLoadError(toProtoError(error)));
    return () => {
      live = false;
    };
  }, [open, where, reloads]);

  // The private copy for "Open in my editor" goes with the dialog.
  useEffect(() => {
    if (!editingPath) return;
    return () => {
      void externalEditor()
        ?.close(editingPath)
        .catch(() => undefined);
    };
  }, [editingPath]);

  const dirty = read !== null && text !== read.text;
  const lines = useMemo(() => text.split("\n"), [text]);
  const bad = useMemo(() => new Set(errors.map((error) => error.line)), [errors]);

  const close = () => {
    setEditingPath(null);
    onClose();
  };

  const apply = async (agreed: Confirm | null) => {
    if (!read || busy) return;
    setBusy(true);
    try {
      let markdown = text;
      const editor = externalEditor();
      if (editingPath && editor) {
        markdown = await editor.read(editingPath);
        setText(markdown);
      }
      const result = await applyMarkdown(
        scopeInput(where),
        markdown,
        { ids: read.ids, revisions: read.revisions },
        agreed ? { archive: agreed.archive, token: agreed.token } : null,
      );
      if (result.status === "applied") {
        pushToast({ title: appliedSummary(t, result), variant: "success" });
        void loadMemories();
        close();
      } else if (result.status === "confirm") {
        setErrors([]);
        setConfirm(result);
      } else {
        setConfirm(null);
        setErrors(result.errors);
      }
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setBusy(false);
    }
  };

  /** Puts the caret at the start of a line and scrolls it into view. */
  const goToLine = useCallback(
    (line: number) => {
      const field = area.current;
      if (!field) return;
      const offset = lines
        .slice(0, Math.max(0, line - 1))
        .reduce((sum, part) => sum + part.length + 1, 0);
      field.focus();
      field.setSelectionRange(offset, offset + (lines[line - 1]?.length ?? 0));
    },
    [lines],
  );

  const editor = externalEditor();
  const openInEditor = async () => {
    if (!editor) return;
    try {
      setEditingPath(await editor.open(text));
    } catch (error) {
      pushToast({ title: String(error), variant: "error" });
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : close())}>
      <DialogContent size="xl">
        <DialogHeader>
          <DialogTitle>{t("text.title")}</DialogTitle>
          <DialogDescription>{t("text.lead")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="q-mtx">
            <div className="q-mtx-bar">
              <ChipSelect
                label={t("text.scope")}
                value={where}
                options={places}
                disabled={dirty || busy}
                onChange={setWhere}
              />
              <span className="grow" />
              {dirty ? (
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy}
                  onClick={() => {
                    setEditingPath(null);
                    setReloads((count) => count + 1);
                  }}
                >
                  {t("text.reload")}
                </Button>
              ) : null}
              {editor && read ? (
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={busy}
                  onClick={() => void openInEditor()}
                >
                  {t("text.openEditor")}
                </Button>
              ) : null}
            </div>
            {editingPath ? <p className="q-mtx-note">{t("text.editorOpen")}</p> : null}
            {loadError ? (
              <div className="q-banner err" role="alert">
                {errorWords(loadError).message}
              </div>
            ) : (
              <div
                className={cn("q-mtx-editor", !read && "loading")}
                aria-busy={!read || undefined}
              >
                <div className="q-mtx-gutter" ref={gutter} aria-hidden>
                  {lines.map((_, index) => (
                    <span
                      // biome-ignore lint/suspicious/noArrayIndexKey: a line number is its index
                      key={index}
                      className={cn(bad.has(index + 1) && "bad")}
                      data-line={index + 1}
                    >
                      {index + 1}
                    </span>
                  ))}
                </div>
                <textarea
                  ref={area}
                  className="q-mtx-area"
                  aria-label={t("text.editor")}
                  aria-invalid={errors.length > 0 || undefined}
                  aria-describedby={errors.length > 0 ? "memory-text-errors" : undefined}
                  value={text}
                  wrap="off"
                  spellCheck={false}
                  autoCapitalize="off"
                  autoCorrect="off"
                  disabled={!read || busy || editingPath !== null}
                  onScroll={(event) => {
                    if (gutter.current) gutter.current.scrollTop = event.currentTarget.scrollTop;
                  }}
                  onChange={(event) => {
                    setText(event.target.value);
                    setConfirm(null);
                  }}
                />
              </div>
            )}
            {errors.length > 0 ? (
              <div className="q-mtx-errors" id="memory-text-errors" role="alert">
                <p className="ttl">{t("text.errorsTitle", { count: errors.length })}</p>
                <ul>
                  {errors.map((error) => (
                    <li key={`${error.line}:${error.code}`}>
                      <button type="button" className="q-link" onClick={() => goToLine(error.line)}>
                        {t("text.line", { line: error.line })}
                      </button>
                      <span>{markdownErrorText(t, error)}</span>
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}
            {confirm ? (
              <div className="q-mtx-confirm" role="alert">
                <p className="ttl">{t("text.confirmTitle", { count: confirm.archive })}</p>
                <p>{t("text.confirmBody")}</p>
                <ul>
                  {confirm.titles.map((title, index) => (
                    // biome-ignore lint/suspicious/noArrayIndexKey: two notes may share a title
                    <li key={index}>{title}</li>
                  ))}
                </ul>
                <div className="acts">
                  <Button size="sm" disabled={busy} onClick={() => void apply(confirm)}>
                    {t("text.confirmApply", { count: confirm.archive })}
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => setConfirm(null)}>
                    {t("text.keepEditing")}
                  </Button>
                </div>
              </div>
            ) : null}
            <p className="q-mem-fine">{t("editor.secretsNote")}</p>
          </div>
        </DialogBody>
        <DialogFooter>
          <span className="q-mtx-count q-num">
            {read ? t("text.notes", { count: read.ids.length }) : null}
          </span>
          <Button variant="ghost" onClick={close}>
            {t("common:cancel")}
          </Button>
          <Button
            onClick={() => void apply(null)}
            disabled={!read || busy || (!dirty && editingPath === null) || confirm !== null}
            aria-busy={busy || undefined}
          >
            {t("text.apply")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
