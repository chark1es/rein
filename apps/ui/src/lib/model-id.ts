/**
 * The characters the daemon trims from a model id or row name: Rust's
 * `str::trim`, Unicode's White_Space property. JavaScript's own `trim()`
 * differs: it also strips U+FEFF (which the daemon keeps as part of the id)
 * and keeps U+0085 (which the daemon strips), so a page using it could match
 * an id the daemon treats as another model.
 */
const WHITE_SPACE =
  "\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
const EDGES = new RegExp(`^[${WHITE_SPACE}]+|[${WHITE_SPACE}]+$`, "gu");

/** A model id or row name trimmed exactly as the daemon trims it. */
export function trimModelId(id: string): string {
  return id.replace(EDGES, "");
}

/**
 * Whether two lists of ids are the same, entry by entry. Ids may hold any
 * character, a newline included, so lists are never compared joined.
 */
export function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}
