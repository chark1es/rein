import type { Attachment } from "@/gen";

/**
 * A React key for one of a message's attachments. The index keeps it unique
 * when a message carries the same file twice (one content address), and for
 * attachments shown from this device's saved copy, which keep no id (ADR-094).
 */
export function attachmentKey(attachment: Attachment, index: number): string {
  return `${index}:${attachment.id || `saved:${attachment.name}`}`;
}
