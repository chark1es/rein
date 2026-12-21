/**
 * Memory as text (ADR-240, text form): Edit as Markdown, the export zip,
 * imports, and Try a prompt. Every call goes to one computer: the one in
 * front (`client` null) or the one a Settings section names.
 */
import type {
  MemoryExportFile,
  MemoryId,
  MemoryImportReport,
  MemoryImportSource,
  MemoryMarkdown,
  MemoryMarkdownApply,
  MemoryPreview,
  MemoryRequest,
  MemoryScopeInput,
  MemoryTextAction,
  MemoryTextOutcome,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";

import { sendMemoryRequest, sendMemoryTo } from "./store";

async function text(
  client: ReinClient | null,
  action: MemoryTextAction,
): Promise<MemoryTextOutcome> {
  const request: MemoryRequest = { type: "text", action };
  const body: ResponseBody = client
    ? await sendMemoryTo(client, request)
    : await sendMemoryRequest(request);
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (body.type !== "memory_text") throw new Error(`expected memory_text, got ${body.type}`);
  return body.outcome;
}

function expectKind<K extends MemoryTextOutcome["kind"]>(
  outcome: MemoryTextOutcome,
  kind: K,
): Extract<MemoryTextOutcome, { kind: K }> {
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (outcome.kind !== kind) throw new Error(`expected ${kind}, got ${outcome.kind}`);
  return outcome as Extract<MemoryTextOutcome, { kind: K }>;
}

/** One scope's notes in use, as Markdown. */
export async function readMarkdown(
  scope: MemoryScopeInput,
  client: ReinClient | null = null,
): Promise<MemoryMarkdown> {
  return expectKind(await text(client, { action: "markdown_get", scope }), "markdown").doc;
}

/** What the text was read as: the notes it held and their revisions then. */
export type MarkdownRead = { ids: MemoryId[]; revisions: number[] };

/** An archive question the person agreed to: its count and the plan's token. */
export type MarkdownConfirmation = { archive: number; token: string };

/**
 * Applies edited Markdown, all or nothing. `read` is what the text held when
 * it was read: only those notes can be archived by a deleted block, and only
 * at the revisions read. `confirm` echoes the archive question the person
 * agreed to; a different plan asks again.
 */
export async function applyMarkdown(
  scope: MemoryScopeInput,
  markdown: string,
  read: MarkdownRead,
  confirm: MarkdownConfirmation | null,
  client: ReinClient | null = null,
): Promise<MemoryMarkdownApply> {
  return expectKind(
    await text(client, {
      action: "markdown_apply",
      scope,
      text: markdown,
      confirm_archive: confirm?.archive ?? null,
      confirm_token: confirm?.token ?? null,
      read_ids: read.ids,
      read_revisions: read.revisions,
    }),
    "applied",
  ).result;
}

/** Every memory as a zip. */
export async function exportZip(client: ReinClient | null = null): Promise<MemoryExportFile> {
  return expectKind(await text(client, { action: "export" }), "export").file;
}

/** Brings notes in through the write path. */
export async function importMemory(
  source: MemoryImportSource,
  asMine: boolean,
  client: ReinClient | null = null,
): Promise<MemoryImportReport> {
  return expectKind(await text(client, { action: "import", source, as_mine: asMine }), "imported")
    .report;
}

/** What memory would add to a new session's first message in a folder's project. */
export async function previewPrompt(
  query: { workspacePath: string | null; prompt: string },
  client: ReinClient | null = null,
): Promise<MemoryPreview> {
  return expectKind(
    await text(client, {
      action: "preview",
      workspace_path: query.workspacePath,
      project_id: null,
      prompt: query.prompt,
    }),
    "preview",
  ).preview;
}

/** A picked file's bytes as base64, for an import. */
export async function fileToBase64(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  const chunk = 0x8000;
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

/** Saves a base64 file the daemon made through the browser's download. */
export function downloadBase64(name: string, base64: string, type: string): void {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  downloadBlob(name, new Blob([bytes], { type }));
}

/** Saves a file through the browser's download. */
export function downloadBlob(name: string, blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = name;
  anchor.rel = "noopener";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/** The largest file an import sends, in bytes (the daemon's limit). */
export const IMPORT_MAX_BYTES = 4 * 1024 * 1024;
