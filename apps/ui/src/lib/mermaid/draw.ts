/**
 * Draws Mermaid source in a worker (ADR-272). Imported the first time a
 * finished block is shown; the worker brings Mermaid, and goes away when idle.
 */
import { cachedDrawing, type Drawing, type DrawingTheme, rememberDrawing } from "./drawings";

export type DrawRequest = { source: string; theme: DrawingTheme };
export type DrawAnswer =
  /** Mermaid and this diagram's code are here; drawing starts now. */
  | { kind: "loaded" }
  /** `null`: Mermaid refuses this source. */
  | { kind: "done"; drawing: Drawing | null }
  /** Something else went wrong; the same source may work later. */
  | { kind: "failed" };

/** Fetching Mermaid's code, over the network in the web app. */
export const LOAD_TIMEOUT_MS = 30_000;
/** Laying out and drawing one diagram. */
export const DRAW_TIMEOUT_MS = 5_000;
/** Mermaid's memory is given back once nothing was drawn for this long. */
export const IDLE_MS = 30_000;

let worker: Worker | null = null;
let idle: ReturnType<typeof setTimeout> | undefined;
/** Diagrams are drawn one after another; never rejects. */
let last: Promise<unknown> = Promise.resolve();

function stopWorker(): void {
  clearTimeout(idle);
  worker?.terminate();
  worker = null;
}

function ask(request: DrawRequest): Promise<Drawing | null> {
  clearTimeout(idle);
  return new Promise((resolve) => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const finish = (drawing: Drawing | null, healthy: boolean) => {
      clearTimeout(timer);
      if (healthy) idle = setTimeout(stopWorker, IDLE_MS);
      else stopWorker();
      resolve(drawing);
    };
    try {
      // Throws where a page may not start workers, such as the website's demo.
      worker ??= new Worker(new URL("./mermaid.worker.ts", import.meta.url), { type: "module" });
      worker.onerror = () => finish(null, false);
      worker.onmessage = ({ data }: MessageEvent<DrawAnswer>) => {
        if (data.kind === "loaded") {
          clearTimeout(timer);
          timer = setTimeout(() => {
            rememberDrawing(request.source, request.theme, null);
            finish(null, false);
          }, DRAW_TIMEOUT_MS);
          return;
        }
        if (data.kind === "done") {
          rememberDrawing(request.source, request.theme, data.drawing);
          finish(data.drawing, true);
          return;
        }
        // A module that failed to load stays failed in this worker.
        finish(null, false);
      };
      timer = setTimeout(() => finish(null, false), LOAD_TIMEOUT_MS);
      worker.postMessage(request);
    } catch {
      finish(null, false);
    }
  });
}

/**
 * The drawing of `source`, or `null` when there is none to show. Skips the
 * work when `cancelled` by the time its turn comes.
 */
export function drawDiagram(
  source: string,
  theme: DrawingTheme,
  cancelled: () => boolean,
): Promise<Drawing | null> {
  const drawing = last.then(() => {
    if (cancelled()) return null;
    const known = cachedDrawing(source, theme);
    return known === undefined ? ask({ source, theme }) : known;
  });
  last = drawing;
  return drawing;
}
