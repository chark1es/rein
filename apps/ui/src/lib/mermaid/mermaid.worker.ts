/**
 * Draws one diagram at a time off the main thread (ADR-272), so a slow layout
 * never freezes the thread view and `draw.ts` can stop it.
 */
import type { DrawAnswer, DrawRequest } from "./draw";
import { loadDiagram, renderDiagram } from "./render";

const answer = (message: DrawAnswer) => self.postMessage(message);

self.addEventListener("message", async (event: MessageEvent<DrawRequest>) => {
  const { source, theme } = event.data;
  try {
    // An unknown kind fails here too; rendering it says so properly.
    await loadDiagram(source).catch(() => {});
    answer({ kind: "loaded" });
    answer({ kind: "done", drawing: await renderDiagram(source, theme) });
  } catch {
    answer({ kind: "failed" });
  }
});
