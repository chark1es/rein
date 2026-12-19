/**
 * The person's instruction layers (ADR-242): what every agent on a computer
 * is told, for all projects and per project, and what each harness really
 * receives. Each computer keeps its own; a page reads and writes through
 * that computer's client.
 */
import type {
  EffectiveInstructions,
  HarnessKind,
  InstructionLayer,
  InstructionLayerRef,
  InstructionPutOutcome,
  InstructionRevision,
  InstructionsRequest,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { secretShell } from "@/lib/platform/secrets";
import { tauriInternals } from "@/lib/platform/tauri";

/** One layer's limit and the two together, in UTF-8 bytes (the daemon's). */
export const LAYER_MAX_BYTES = 8 * 1024;
export const LAYERS_TOTAL_MAX_BYTES = 16 * 1024;

type Requester = (request: InstructionsRequest) => Promise<ResponseBody>;
let requester: Requester | null = null;

/** Answers every request in tests instead of a daemon. */
export function setInstructionsRequesterForTests(next: Requester | null): void {
  requester = next;
}

/** Whether the computer behind `client` keeps instructions. */
export function instructionsSupported(client: ReinClient | null): boolean {
  return requester !== null || Boolean(client?.instructions);
}

async function send(client: ReinClient, request: InstructionsRequest): Promise<ResponseBody> {
  if (requester) return requester(request);
  return client.request({ type: "instructions", request });
}

function expect<T extends ResponseBody["type"]>(
  body: ResponseBody,
  type: T,
): Extract<ResponseBody, { type: T }> {
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (body.type !== type) throw new Error(`expected ${type}, got ${body.type}`);
  return body as Extract<ResponseBody, { type: T }>;
}

export async function readLayer(
  client: ReinClient,
  layer: InstructionLayerRef,
): Promise<InstructionLayer> {
  return expect(await send(client, { type: "get", layer }), "instruction_layer").layer;
}

export async function saveLayer(
  client: ReinClient,
  layer: InstructionLayerRef,
  body: string,
  inheritGlobal: boolean | null,
  baseRevision: number,
): Promise<InstructionPutOutcome> {
  return expect(
    await send(client, {
      type: "put",
      layer,
      body,
      inherit_global: inheritGlobal,
      base_revision: baseRevision,
    }),
    "instruction_put",
  ).outcome;
}

export async function layerHistory(
  client: ReinClient,
  layer: InstructionLayerRef,
): Promise<InstructionRevision[]> {
  return expect(await send(client, { type: "history", layer }), "instruction_history").revisions;
}

export async function readEffective(
  client: ReinClient,
  query: {
    harness: HarnessKind;
    workspacePath?: string | null;
    threadId?: string | null;
  },
): Promise<EffectiveInstructions> {
  return expect(
    await send(client, {
      type: "effective",
      harness: query.harness,
      workspace_path: query.workspacePath ?? null,
      project_id: null,
      thread_id: query.threadId ?? null,
    }),
    "instructions_effective",
  ).view;
}

/** The size the daemon counts: UTF-8 bytes of the text as it will be kept. */
export function layerBytes(text: string): number {
  return new TextEncoder().encode(text.trim()).length;
}

/** The first line of a version, for the history list. */
export function firstLine(text: string): string {
  return text.trim().split("\n", 1)[0] ?? "";
}

/**
 * The desktop's "Open in my editor": a private temp file the system's
 * default app opens, read back on Apply. `null` outside the desktop app.
 */
export type ExternalEditor = {
  open(text: string): Promise<string>;
  read(path: string): Promise<string>;
  close(path: string): Promise<void>;
};

let editorForTests: ExternalEditor | null | undefined;

/** Replaces the desktop editor bridge in tests (`null` for none). */
export function setExternalEditorForTests(next: ExternalEditor | null | undefined): void {
  editorForTests = next;
}

export function externalEditor(): ExternalEditor | null {
  if (editorForTests !== undefined) return editorForTests;
  if (typeof window === "undefined" || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    open: (text) => shell.invoke<string>("instructions_edit_open", { text }),
    read: (path) => shell.invoke<string>("instructions_edit_read", { path }),
    close: async (path) => {
      await shell.invoke("instructions_edit_close", { path });
    },
  };
}
