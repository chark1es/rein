/**
 * The computer that a dialog or a row was opened for: a connection, and the number of
 * the computer it led to by then ({@link ReinClient.computer}). Another one can come to
 * the front, or answer at the same address, while it is on screen. What was typed or
 * confirmed there is not about that one.
 */
import type { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";

export type OpenedOn = { readonly client: ReinClient; readonly computer: number };

/** What is opened, or begun, now is for the computer in front. Null before there is one. */
export function openedOn(): OpenedOn | null {
  try {
    const client = getClient();
    return { client, computer: client.computer };
  } catch {
    return null;
  }
}

/** Whether its connection still leads there. 0 is one that had not answered yet: whichever does. */
export function isStillOn({ client, computer }: OpenedOn): boolean {
  return !computer || client.computer === computer;
}

/** Whether it is the computer in front. */
export function isInFront(on: OpenedOn): boolean {
  return openedOn()?.client === on.client && isStillOn(on);
}

/** For a request: throws, with words for it, where another computer answers by now. */
export function assertStillOn(on: OpenedOn): void {
  if (!isStillOn(on)) {
    throw new ReinRequestError(clientProto("internal", "computerReplaced"));
  }
}
