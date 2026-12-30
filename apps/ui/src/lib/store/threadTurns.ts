/**
 * The order of a person's presses on one thread (ADR-296). Some requests wait
 * before they go: a bulk action lets a few out at a time, and an Undo follows
 * the answer of what it undoes. A later press on the same thread must not go
 * past them, or the older one would have the last word.
 *
 * So every press takes its place in the line of each thread it changes, at the
 * press, and its request goes when it is first in all of them. Threads in no
 * common press never wait for each other. A press only ever waits for earlier
 * ones, so no two can wait for each other.
 */

const last = new Map<string, Promise<void>>();

type Turn = {
  /** Resolves when every earlier press is answered; null when there is none. */
  ready: Promise<unknown> | null;
  /** The press was answered: the next one goes. */
  done: () => void;
};

function takeTurn(threads: readonly string[]): Turn {
  const ahead = new Set(threads.flatMap((thread) => last.get(thread) ?? []));
  let answered: () => void = () => undefined;
  const mine = new Promise<void>((resolve) => {
    answered = resolve;
  });
  for (const thread of threads) last.set(thread, mine);
  return {
    ready: ahead.size > 0 ? Promise.all(ahead) : null,
    done: () => {
      for (const thread of threads) if (last.get(thread) === mine) last.delete(thread);
      answered();
    },
  };
}

/** Runs `run` in the line of `threads`: at once when nothing is ahead of it. */
export async function inTurn<T>(threads: readonly string[], run: () => Promise<T>): Promise<T> {
  const turn = takeTurn(threads);
  try {
    if (turn.ready) await turn.ready;
    return await run();
  } finally {
    turn.done();
  }
}

/** Runs `run` for each entry, one after the other, with every place taken now. */
export async function inTurnOneByOne<T>(
  entries: readonly T[],
  threadsOf: (entry: T) => readonly string[],
  run: (entry: T, index: number) => Promise<void>,
): Promise<void> {
  const turns = entries.map((entry) => takeTurn(threadsOf(entry)));
  try {
    for (const [index, entry] of entries.entries()) {
      const turn = turns[index];
      if (turn?.ready) await turn.ready;
      await run(entry, index);
      turn?.done();
    }
  } finally {
    for (const turn of turns) turn.done();
  }
}

/** Tests share this module, and some never answer what they sent. */
export function resetThreadTurnsForTests(): void {
  last.clear();
}
