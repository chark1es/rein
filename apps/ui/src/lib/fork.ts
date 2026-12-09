import type { StreamTurn } from "@/lib/store/projection";

/**
 * The turn id a fork from this row should name, or `null` when the daemon has
 * no settled turn to copy.
 *
 * A user cue shows the person's message as its own row, so it names the daemon
 * turn it belongs to in `forkTurnId`. That turn's own row says whether it has
 * settled: a prompt whose turn is still running, or was queued behind another
 * turn and has not started, cannot be forked yet. Copied history has no live
 * daemon row and is settled by definition.
 */
export function forkableTurn(turn: StreamTurn, turns: StreamTurn[]): string | null {
  // A provider-switch or move divider is a row the UI made, not a daemon
  // turn: naming it would ask the daemon for a turn it never had.
  if (turn.divider) return null;
  if (turn.forkTurnId) {
    if (turn.imported) return turn.forkTurnId;
    const daemonTurn = turnById(turns, turn.forkTurnId);
    if (!daemonTurn || daemonTurn.status === "running") return null;
    return turn.forkTurnId;
  }
  // A prompt row is never itself a turn. One with no owner — an older
  // journal's queued prompt, whose real turn the projection cannot name — is
  // refused rather than sent as a turn id the daemon does not have.
  if (turn.id.startsWith("cue:")) return null;
  if (turn.status === "running") return null;
  if (turn.items.length === 0) return null;
  return turn.id;
}

/**
 * Each turns array's rows by id (the first row with an id wins, as `find`
 * would). Every cue row of a thread asks this of the same array, so one
 * index per array keeps a redraw linear instead of a scan per row.
 */
const turnIndexes = new WeakMap<StreamTurn[], Map<string, StreamTurn>>();

function turnById(turns: StreamTurn[], id: string): StreamTurn | undefined {
  let index = turnIndexes.get(turns);
  if (!index) {
    index = new Map();
    for (const candidate of turns) {
      if (!index.has(candidate.id)) index.set(candidate.id, candidate);
    }
    turnIndexes.set(turns, index);
  }
  return index.get(id);
}

/**
 * The newest turn a fork can name, when there is one.
 *
 * Rows are not in logical order: a queued prompt's cue is written when it
 * arrives, while its daemon turn only appears when it starts, after later
 * cues. Each row is ordered by the position of the cue that introduced its
 * turn, so a promoted turn never hides a later prompt that is still waiting.
 * The cue is preferred on a tie because it is the row that also names a
 * prompt-only turn whose daemon row stays empty. A divider (a provider switch
 * or a move) is never a turn, so the newest real turn before it is named.
 */
export function latestForkableTurn(turns: StreamTurn[]): string | null {
  // Turn arrays are copy-on-write (ADR-114): the same array has the same answer.
  const known = latestCache.get(turns);
  if (known !== undefined) return known;
  const answer = findLatestForkableTurn(turns);
  latestCache.set(turns, answer);
  return answer;
}

const latestCache = new WeakMap<StreamTurn[], string | null>();

/** One pass over the rows, plus one lookup for the winner's own daemon row. */
function findLatestForkableTurn(turns: StreamTurn[]): string | null {
  // Where the first cue naming each daemon turn sits.
  const cueAt = new Map<string, number>();
  turns.forEach((turn, index) => {
    if (turn.forkTurnId && !cueAt.has(turn.forkTurnId)) cueAt.set(turn.forkTurnId, index);
  });
  let best: StreamTurn | null = null;
  let bestPosition = -1;
  turns.forEach((turn, index) => {
    if (turn.divider) return;
    const position = turn.forkTurnId ? index : (cueAt.get(turn.id) ?? index);
    const cue = turn.id.startsWith("cue:");
    if (position > bestPosition || (position === bestPosition && cue)) {
      best = turn;
      bestPosition = position;
    }
  });
  if (!best) return null;
  return forkableTurn(best, turns);
}
