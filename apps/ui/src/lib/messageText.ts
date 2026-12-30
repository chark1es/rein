/** A message that starts with a command (`/goal`), not with a path or a comment (`//`). */
const COMMAND = /^\s*\/[\p{L}\d]/u;

/**
 * What a message is sent and recalled as: without the blank lines before it
 * and the space after it. The first of several lines keeps its indentation,
 * so pasted code does not lose it on that line alone.
 */
export function trimMessage(text: string): string {
  const body = text.trimEnd();
  if (!body.trimStart().includes("\n") || COMMAND.test(body)) return body.trimStart();
  return body.replace(/^(?:[^\S\n]*\n)+/, "");
}
