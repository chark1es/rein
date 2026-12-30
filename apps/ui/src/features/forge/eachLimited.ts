/** Workspaces whose git remotes are read at once. Each read runs git on the computer. */
export const REMOTE_READS = 4;

/**
 * Runs `run` for every item in order, at most `limit` at a time. No further
 * item starts once `stopped` says so. `run` handles its own failures.
 */
export async function eachLimited<T>(
  items: readonly T[],
  limit: number,
  run: (item: T) => Promise<void>,
  stopped: () => boolean,
): Promise<void> {
  let next = 0;
  const lane = async () => {
    while (next < items.length && !stopped()) {
      const item = items[next] as T;
      next += 1;
      await run(item);
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, lane));
}
