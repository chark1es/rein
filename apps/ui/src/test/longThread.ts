import type { Event, ThreadSummary } from "@/gen";

/**
 * A long thread's journal as the daemon replays it: per turn, a prompt, a
 * reply streamed as many small `message_delta`s, some tool calls and the
 * turn's end. Real journals keep every delta (journal.rs), so this is the
 * shape a cold open folds. Used by the projection and render budgets (ADR-114).
 */
export function longThreadEvents(
  threadId: string,
  options: { turns?: number; deltasPerTurn?: number; toolsPerTurn?: number } = {},
): Array<{ seq: number; event: Event }> {
  const turns = options.turns ?? 200;
  const deltasPerTurn = options.deltasPerTurn ?? 60;
  const toolsPerTurn = options.toolsPerTurn ?? 8;
  const out: Array<{ seq: number; event: Event }> = [];
  let seq = 0;
  const push = (event: Event) => {
    seq += 1;
    out.push({ seq, event });
  };
  for (let index = 0; index < turns; index += 1) {
    const turnId = `turn_${index}`;
    const at = new Date(Date.UTC(2026, 0, 1, 0, 0, index)).toISOString();
    push({
      type: "item_completed",
      thread_id: threadId,
      turn_id: turnId,
      item: {
        kind: "message",
        item_id: `item_user_${index}`,
        role: "user",
        text: `Prompt number ${index}: please look at the code and fix it.`,
        attachments: [],
      },
    });
    push({ type: "turn_started", thread_id: threadId, turn_id: turnId, started_at: at });
    for (let tool = 0; tool < toolsPerTurn; tool += 1) {
      const call = {
        tool_call_id: `call_${index}_${tool}`,
        name: "Bash",
        status: "running" as const,
        summary: `cargo test -p crate_${tool}`,
        input: { command: `cargo test -p crate_${tool}` },
        output: null,
        started_at: at,
        completed_at: null,
      };
      push({ type: "tool_call", thread_id: threadId, turn_id: turnId, tool_call: call });
      push({
        type: "tool_call",
        thread_id: threadId,
        turn_id: turnId,
        tool_call: { ...call, status: "completed", output: "ok", completed_at: at },
      });
    }
    const itemId = `item_reply_${index}`;
    let text = "";
    for (let delta = 0; delta < deltasPerTurn; delta += 1) {
      const piece = `word${delta} `;
      text += piece;
      push({
        type: "message_delta",
        thread_id: threadId,
        turn_id: turnId,
        item_id: itemId,
        text: piece,
      });
    }
    push({
      type: "item_completed",
      thread_id: threadId,
      turn_id: turnId,
      item: { kind: "message", item_id: itemId, role: "assistant", text, attachments: [] },
    });
    push({
      type: "turn_completed",
      thread_id: threadId,
      turn_id: turnId,
      status: "completed",
      usage: {
        input_tokens: 1000,
        output_tokens: 200,
        cached_input_tokens: 0,
        cost_micros: 0,
        duration_ms: 1000,
        generation_ms: 900,
        tps: 50,
      },
    });
  }
  return out;
}

/** A plain summary for a fixture thread. */
export function fixtureSummary(
  threadId: string,
  patch: Partial<ThreadSummary> = {},
): ThreadSummary {
  return {
    thread_id: threadId,
    title: `Thread ${threadId}`,
    ...patch,
  } as ThreadSummary;
}
