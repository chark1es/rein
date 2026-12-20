/**
 * How large a message may be. The daemon reassembles a request split into
 * `chunk` envelopes up to 8 MiB and refuses anything larger
 * (`MAX_CHUNKED_FRAME_BYTES` in the daemon's server), so a longer message is
 * stopped here with words that say why, and the draft stays.
 */

import { formatNumber, i18n } from "@/lib/i18n";

/** The largest request frame the daemon takes, in bytes. */
export const MAX_REQUEST_FRAME_BYTES = 8 * 1024 * 1024;
/** Room left for the request's other fields and the envelope. */
const FRAME_HEADROOM_BYTES = 64 * 1024;
/** The most a message's text may take once encoded into the request. */
export const MAX_MESSAGE_BYTES = MAX_REQUEST_FRAME_BYTES - FRAME_HEADROOM_BYTES;

/**
 * The bytes `text` takes inside a request frame: JSON-escaped, as UTF-8.
 * A text short enough that even its worst case (six bytes per UTF-16 unit,
 * `\u0000`) fits is not measured.
 */
export function messageBytes(text: string): number {
  return new TextEncoder().encode(JSON.stringify(text)).length;
}

/** Whether `text` is too long for the daemon to take as one message. */
export function messageTooLong(text: string): boolean {
  if (text.length * 6 + 2 <= MAX_MESSAGE_BYTES) return false;
  return messageBytes(text) > MAX_MESSAGE_BYTES;
}

/** Says a message is too long, with its size and the limit; the draft stays. */
export function tooLongError(text: string): { message: string; hint: string } {
  const mib = (bytes: number) =>
    `${formatNumber(bytes / (1024 * 1024), { minimumFractionDigits: 1, maximumFractionDigits: 1 })} MiB`;
  return {
    message: i18n.t("shell:errors.messageTooLong.message", { size: mib(messageBytes(text)) }),
    hint: i18n.t("shell:errors.messageTooLong.hint", { max: mib(MAX_MESSAGE_BYTES) }),
  };
}
