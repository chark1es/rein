/**
 * Binary relay data frames, shared with `rein-protocol`'s
 * `RelayFrame::encode_binary` (ADR-211).
 *
 * A relay socket that asks with `binary=1` gets each `data` frame as one
 * binary WebSocket message instead of JSON with a base64 payload:
 *
 * ```text
 * 0    1  kind (1 = data)
 * 1    1  conn_id length n (1..=128)
 * 2    n  conn_id, UTF-8
 * 2+n  …  payload (one opaque Noise packet)
 * ```
 *
 * Every other relay frame stays JSON. A socket sends its own data this way
 * only after the relay has sent it one: an older relay refuses binary
 * messages, and never sends any.
 */

/** First byte of a binary relay data frame. */
export const RELAY_BINARY_DATA = 1;

/** The longest `conn_id` a relay accepts, in bytes. */
const MAX_CONN_ID_BYTES = 128;

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

/** `url` with `binary=1`, which asks the relay for binary data frames. */
export function withBinaryRelayFrames(url: string): string {
  const [base, hash] = splitOnce(url, "#");
  const separator = base.includes("?") ? "&" : "?";
  const asked = `${base}${separator}binary=1`;
  return hash === null ? asked : `${asked}#${hash}`;
}

/** One `data` frame as a binary message, or `null` for a `conn_id` it cannot carry. */
export function encodeBinaryRelayData(connId: string, payload: Uint8Array): Uint8Array | null {
  const id = encoder.encode(connId);
  if (id.length === 0 || id.length > MAX_CONN_ID_BYTES) return null;
  const out = new Uint8Array(2 + id.length + payload.length);
  out[0] = RELAY_BINARY_DATA;
  out[1] = id.length;
  out.set(id, 2);
  out.set(payload, 2 + id.length);
  return out;
}

/** Reads one binary relay message, or `null` when it is not a well-formed data frame. */
export function decodeBinaryRelayData(
  bytes: Uint8Array,
): { connId: string; payload: Uint8Array } | null {
  if (bytes.length < 2 || bytes[0] !== RELAY_BINARY_DATA) return null;
  const length = bytes[1] ?? 0;
  if (length === 0 || length > MAX_CONN_ID_BYTES || bytes.length < 2 + length) return null;
  let connId: string;
  try {
    connId = decoder.decode(bytes.subarray(2, 2 + length));
  } catch {
    return null;
  }
  return { connId, payload: bytes.subarray(2 + length) };
}

function splitOnce(value: string, separator: string): [string, string | null] {
  const at = value.indexOf(separator);
  return at < 0 ? [value, null] : [value.slice(0, at), value.slice(at + 1)];
}
