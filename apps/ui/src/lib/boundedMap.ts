/**
 * Sets `key` as the newest entry of `map` and drops the oldest entries past
 * `max`. For module-level caches and memories that would otherwise grow by
 * one entry per thread, workspace or row seen while the app stays open.
 */
export function setBounded<K, V>(map: Map<K, V>, key: K, value: V, max: number): void {
  map.delete(key);
  map.set(key, value);
  if (map.size <= max) return;
  for (const oldest of map.keys()) {
    if (map.size <= max) break;
    if (oldest === key) continue;
    map.delete(oldest);
  }
}
