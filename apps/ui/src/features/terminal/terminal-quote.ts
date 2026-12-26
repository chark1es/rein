import { i18n } from "@/lib/i18n";

/**
 * Selected terminal output as a message part: which terminal it is from, then
 * the text in a code block whose fence is longer than any run of backticks in
 * it, then an empty line for the person's words.
 */
export function terminalBlock(name: string, text: string): string {
  const body = text
    .replace(/\r\n?/g, "\n")
    .replace(/[ \t]+$/gm, "")
    .replace(/^\n+|\n+$/g, "");
  const longest = Math.max(0, ...Array.from(body.matchAll(/`+/g), (run) => run[0].length));
  const fence = "`".repeat(Math.max(3, longest + 1));
  return `${i18n.t("thread:terminal.quoted", { name })}\n${fence}\n${body}\n${fence}\n\n`;
}
