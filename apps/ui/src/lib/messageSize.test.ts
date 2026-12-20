import { describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { MAX_MESSAGE_BYTES, messageBytes, messageTooLong, tooLongError } from "./messageSize";

await ensureNamespaces(["shell"]);

describe("message size", () => {
  it("measures the text as the request carries it: escaped, in UTF-8", () => {
    expect(messageBytes("hi")).toBe(4);
    expect(messageBytes('a"b')).toBe(6);
    expect(messageBytes("é")).toBe(4);
  });

  it("lets anything under the limit through and stops what is over it", () => {
    expect(messageTooLong("short")).toBe(false);
    expect(messageTooLong("x".repeat(MAX_MESSAGE_BYTES - 2))).toBe(false);
    expect(messageTooLong("x".repeat(MAX_MESSAGE_BYTES - 1))).toBe(true);
    // Escaping counts: each backslash is written as two bytes.
    expect(messageTooLong("\\n".repeat(MAX_MESSAGE_BYTES / 2))).toBe(true);
  });

  it("names the size and the limit", () => {
    const words = tooLongError("x".repeat(9 * 1024 * 1024));
    expect(words.message).toContain("9.0 MiB");
    expect(words.hint).toContain("7.9 MiB");
  });
});
