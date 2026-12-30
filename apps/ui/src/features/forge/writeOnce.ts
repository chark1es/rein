/**
 * How a change to a forge or a tracker is sent, and how a lost answer to it is told
 * apart from a refusal. It has no words of its own: pull request and issue pages load
 * their texts apart from each other, and each brings its own.
 */
import type { ClientRequest, ProtoErrorCode, ResponseBody } from "@/gen";
import { neverDispatched, outcomeUnknown, type ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";

/** A request was held back here, so nothing was read or changed. */
export class NotSentError extends Error {}

/** A write was sent and no answer came back, so it may have been made. */
export class WriteUnconfirmedError extends Error {}

/** The answers that say a change was turned down, so nothing was made. */
const REFUSALS: ReadonlySet<ProtoErrorCode> = new Set([
  "conflict",
  "forbidden",
  "invalid_request",
  "not_found",
  "rate_limited",
  "unauthorized",
  "unsupported",
]);

/**
 * Whether a write was turned down, or never left, so nothing changed. Any other
 * failure can be of a change that was made: a lost answer, and a forge that did
 * not answer the computer.
 */
export function wasRefused(cause: unknown): boolean {
  return (
    cause instanceof NotSentError ||
    neverDispatched(cause) ||
    REFUSALS.has(toProtoError(cause).code)
  );
}

/** What is said of a write that waits for another account's, and of a lost answer. */
export type WriteWords = { pending: () => string; lost: () => string };

// Account ids are local to a daemon. Even equal (or missing) ids on two
// connections must never make one computer claim another computer's write.
const sending = new Map<
  string,
  { client: ReinClient; account: unknown; work: Promise<ResponseBody> }
>();

/** The same change has the same key, whichever account makes it. */
function writeKey(request: ClientRequest): { account: unknown; key: string } {
  const { account_id: account, ...change } = request as { account_id?: unknown };
  return { account, key: JSON.stringify(change) };
}

/**
 * Sends one write once. The same write joins the one still on its way, and a
 * lost answer is told apart from a refusal, so nobody repeats a change that
 * was made. Nothing here sends a write again. Another account's write is
 * refused meanwhile: joining would pass one account's change off as the
 * other's, and sending it would make the change twice.
 */
export function writeOnce(
  client: ReinClient,
  request: ClientRequest,
  send: () => Promise<ResponseBody>,
  words: WriteWords,
): Promise<ResponseBody> {
  const { account, key } = writeKey(request);
  const earlier = sending.get(key);
  if (earlier) {
    return earlier.client === client && earlier.account === account
      ? earlier.work
      : Promise.reject(new NotSentError(words.pending()));
  }
  const work = send()
    .catch((cause: unknown) => {
      if (!outcomeUnknown(cause) || neverDispatched(cause)) throw cause;
      throw new WriteUnconfirmedError(words.lost(), { cause });
    })
    .finally(() => sending.delete(key));
  sending.set(key, { client, account, work });
  return work;
}
