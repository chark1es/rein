import "@/styles/memory.css";
import "./memoryText.css";

import type { TFunction } from "i18next";
import { useEffect, useRef, useState } from "react";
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
import { Switch } from "@/components/ui/switch";
import type { MemoryImportReport, MemoryImportSource, ProtoError } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { formatList } from "@/lib/i18n";
import { pushToast } from "@/lib/toast";

import { sendMemoryTo } from "./store";
import {
  downloadBase64,
  downloadBlob,
  exportZip,
  fileToBase64,
  IMPORT_MAX_BYTES,
  importMemory,
} from "./textStore";

/** What an import did, in one or two lines. */
export function importSummary(t: TFunction<"memory">, report: MemoryImportReport): string {
  const head =
    report.imported === 0
      ? t("import.none")
      : report.as_mine
        ? t("import.importedMine", { count: report.imported })
        : t("import.importedSuggested", { count: report.imported });
  const rest = [
    report.duplicates > 0 ? t("import.duplicates", { count: report.duplicates }) : null,
    report.deleted > 0 ? t("import.deleted", { count: report.deleted }) : null,
    report.secrets > 0 ? t("import.secrets", { count: report.secrets }) : null,
    report.skipped > 0 ? t("import.skipped", { count: report.skipped }) : null,
  ].filter((part): part is string => part !== null);
  return rest.length === 0 ? head : `${head} ${t("import.rest", { list: formatList(rest) })}`;
}

/**
 * Downloads every memory of one computer as a zip. A computer on an older
 * rein that cannot make one answers the JSON export instead.
 */
export async function downloadMemoryZip(client: ReinClient): Promise<void> {
  let file: Awaited<ReturnType<typeof exportZip>>;
  try {
    file = await exportZip(client);
  } catch (error) {
    if (toProtoError(error).code !== "invalid_request") throw error;
    const body = await sendMemoryTo(client, { type: "export" });
    // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
    if (body.type !== "memory_export") throw new Error(body.type);
    downloadBlob(
      `rein-memory-${body.export.exported_at.slice(0, 10)}.json`,
      new Blob([JSON.stringify(body.export, null, 2)], { type: "application/json" }),
    );
    return;
  }
  downloadBase64(file.name, file.data_base64, "application/zip");
}

/**
 * Import (ADR-240, text form): a rein export (its zip, `memory.json` or one
 * Markdown file) or Claude Code's auto-memory on the computer. Notes wait
 * under Suggested unless the person imports them as theirs; credentials are
 * refused and counted, and notes deleted here stay deleted.
 */
export function ImportMemoryDialog({
  open,
  onClose,
  client,
  computer,
  onImported,
}: {
  open: boolean;
  onClose: () => void;
  client: ReinClient;
  /** The computer's name, for "Claude Code's notes on …". */
  computer: string;
  onImported?: (report: MemoryImportReport) => void;
}) {
  const { t } = useTranslation(["memory", "common"]);
  const [asMine, setAsMine] = useState(false);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<MemoryImportReport | null>(null);
  const [error, setError] = useState<ProtoError | string | null>(null);
  const picker = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setReport(null);
    setError(null);
    setBusy(false);
  }, [open]);

  const run = async (source: () => Promise<MemoryImportSource>) => {
    setBusy(true);
    setError(null);
    setReport(null);
    try {
      const done = await importMemory(await source(), asMine, client);
      setReport(done);
      onImported?.(done);
    } catch (caught) {
      setError(toProtoError(caught));
    } finally {
      setBusy(false);
    }
  };

  const fromFile = (file: File) => {
    if (file.size > IMPORT_MAX_BYTES) {
      setReport(null);
      setError(t("import.tooLarge"));
      return;
    }
    void run(async () => ({
      kind: "file",
      name: file.name,
      data_base64: await fileToBase64(file),
    }));
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("import.title")}</DialogTitle>
          <DialogDescription>{t("import.lead")}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="q-mtx-import">
            <div className="q-mem-pin">
              <span className="txt">
                <span className="pt">{t("import.asMine")}</span>
                <span className="ps">{t("import.asMineHint")}</span>
              </span>
              <Switch
                checked={asMine}
                aria-label={t("import.asMine")}
                disabled={busy}
                onCheckedChange={() => setAsMine(!asMine)}
              />
            </div>
            <div className="q-mtx-source">
              <span className="txt">
                <span className="pt">{t("import.file")}</span>
                <span className="ps">{t("import.fileHint")}</span>
              </span>
              <Button variant="secondary" disabled={busy} onClick={() => picker.current?.click()}>
                {t("import.pick")}
              </Button>
              <input
                ref={picker}
                type="file"
                hidden
                accept=".zip,.json,.md,application/zip,application/json,text/markdown"
                aria-label={t("import.pick")}
                onChange={(event) => {
                  const file = event.target.files?.[0];
                  event.target.value = "";
                  if (file) fromFile(file);
                }}
              />
            </div>
            <div className="q-mtx-source">
              <span className="txt">
                <span className="pt">{t("import.claude")}</span>
                <span className="ps">{t("import.claudeHint", { computer })}</span>
              </span>
              <Button
                variant="secondary"
                disabled={busy}
                onClick={() => void run(async () => ({ kind: "claude_code" }))}
              >
                {t("import.claudeAction")}
              </Button>
            </div>
            {report ? (
              <p className="q-mtx-note" role="status">
                {importSummary(t, report)}
              </p>
            ) : null}
            {error ? (
              <div className="q-banner err" role="alert">
                {typeof error === "string" ? error : errorWords(error).message}
              </div>
            ) : null}
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant={report ? "default" : "ghost"} onClick={onClose}>
            <SwapLabel labels={[t("common:cancel"), t("common:done")]} on={report !== null} />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Export and Import rows for one computer's storage in Settings → Memory. */
export function MemoryTransferRows({
  client,
  computer,
  editable,
  memoryOn,
  onImported,
}: {
  client: ReinClient;
  computer: string;
  /** This device may export and import here (admin). */
  editable: boolean;
  /** Import needs memory on; export works either way. */
  memoryOn: boolean;
  onImported?: () => void;
}) {
  const { t } = useTranslation(["memory", "common"]);
  const [exporting, setExporting] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const download = async () => {
    setExporting(true);
    try {
      await downloadMemoryZip(client);
    } catch (error) {
      pushToast({ title: errorWords(toProtoError(error)).message, variant: "error" });
    } finally {
      setExporting(false);
    }
  };
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("settings.export")}</div>
          <div className="s">{t("settings.exportHint")}</div>
        </div>
        <div className="ctl">
          <Button
            variant="secondary"
            disabled={!editable || exporting}
            aria-busy={exporting || undefined}
            onClick={() => void download()}
          >
            {t("settings.exportAction")}
          </Button>
        </div>
      </div>
      {memoryOn ? (
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("import.row")}</div>
            <div className="s">{t("import.rowHint")}</div>
          </div>
          <div className="ctl">
            <Button variant="secondary" disabled={!editable} onClick={() => setImportOpen(true)}>
              {t("import.open")}
            </Button>
          </div>
        </div>
      ) : null}
      <ImportMemoryDialog
        open={importOpen}
        onClose={() => setImportOpen(false)}
        client={client}
        computer={computer}
        onImported={() => onImported?.()}
      />
    </>
  );
}
