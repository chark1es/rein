import type { TurnStatus } from "@/gen";
import type { StreamTurn } from "@/lib/store/projection";
import { latestRealTurn } from "@/lib/store/projection";

/** How long after anything was read out the next running step is, in ms. */
export const STEP_PAUSE_MS = 10_000;

/** Something a screen reader is told about the open thread. */
export type News =
  | { kind: "message"; text: string }
  | { kind: "step"; tool: string }
  | { kind: "approval" }
  | { kind: "ended"; status: TurnStatus };

/**
 * What of a thread was read out (ADR-315). Read from the log, not from the
 * page: the stream only has the rows near the reader in it, and mounts old ones
 * again as they scroll. History, wherever it joins, is no news.
 */
export class TurnNews {
  private turnId: string | null = null;
  private status: StreamTurn["status"] = "completed";
  private readonly known = new Set<string>();
  private step: string | null = null;
  private saidAt = Number.NEGATIVE_INFINITY;

  constructor(turns: readonly StreamTurn[]) {
    this.know(latestRealTurn(turns));
  }

  /** What is new since the last call, in the order it happened. */
  next(turns: readonly StreamTurn[], now: number): News[] {
    const newest = latestRealTurn(turns);
    const news: News[] = [];
    if (newest?.id !== this.turnId) {
      // The end of the turn before may come in one flush with the next start.
      const before = turns.find((turn) => turn.id === this.turnId);
      if (before) news.push(...this.newsOf(before));
      this.know(null);
      // Only a turn under way is news: one that is over by the time it is
      // first seen was read in, after a drop or with the thread.
      if (newest?.status !== "running" || newest.imported) this.know(newest);
      else {
        this.turnId = newest.id;
        this.status = "running";
      }
    }
    if (newest && newest.id === this.turnId) news.push(...this.newsOf(newest));
    if (news.length > 0) this.saidAt = now;
    else if (newest?.status === "running" && now - this.saidAt >= STEP_PAUSE_MS) {
      const step = runningStep(newest);
      if (step !== null && step.id !== this.step) {
        this.step = step.id;
        this.saidAt = now;
        news.push({ kind: "step", tool: step.tool });
      }
    }
    return news;
  }

  /** Takes all that `turn` holds as read. A reply still being written is not. */
  private know(turn: StreamTurn | null): void {
    this.turnId = turn?.id ?? null;
    this.status = turn?.status ?? "completed";
    this.known.clear();
    this.step = turn ? (runningStep(turn)?.id ?? null) : null;
    for (const item of turn?.items ?? []) {
      if (item.kind !== "message" || !item.streaming) this.known.add(item.itemId);
    }
  }

  private newsOf(turn: StreamTurn): News[] {
    const messages: News[] = [];
    let asks = false;
    for (const item of turn.items) {
      if (item.kind === "approval") {
        if (!this.known.has(item.itemId)) asks = true;
      } else if (
        item.kind !== "message" ||
        item.role !== "assistant" ||
        item.streaming ||
        item.text.trim() === "" ||
        this.known.has(item.itemId)
      ) {
        continue;
      } else {
        messages.push({ kind: "message", text: item.text });
      }
      this.known.add(item.itemId);
    }
    // More than two at once were read in together: the newest says where it is.
    const news = messages.length > 2 ? messages.slice(-1) : messages;
    if (asks && turn.status === "running") news.push({ kind: "approval" });
    if (this.status === "running" && turn.status !== "running") {
      news.push({ kind: "ended", status: turn.status });
    }
    this.status = turn.status;
    return news;
  }
}

/** The newest call that runs now. Its name only: input and thinking are not read out. */
function runningStep(turn: StreamTurn): { id: string; tool: string } | null {
  for (let index = turn.items.length - 1; index >= 0; index -= 1) {
    const item = turn.items[index];
    if (item?.kind === "tool" && item.toolCall.status === "running") {
      return { id: item.itemId, tool: item.toolCall.name };
    }
  }
  return null;
}
