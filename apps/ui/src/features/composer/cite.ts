import { appendToComposer } from "@/lib/store/appStore";

/**
 * Text as a Markdown quote: every line behind "> ", blank lines kept as ">",
 * then an empty line so the person's comment starts a new paragraph.
 */
export function quoteBlock(text: string): string {
  const lines = text
    .replace(/\r\n?/g, "\n")
    .replace(/^\n+|\s+$/g, "")
    .split("\n");
  if (lines.length === 1 && lines[0] === "") return "";
  return `${lines.map((line) => (line.trim() ? `> ${line}` : ">")).join("\n")}\n\n`;
}

/**
 * Quotes a selection from the thread into its composer, below any draft,
 * with the caret after the quote (T3's "Cite in composer", ADR-110).
 */
export function citeIntoComposer(threadId: string, text: string): boolean {
  const quote = quoteBlock(text);
  if (!quote) return false;
  appendToComposer(threadId, quote);
  return true;
}
