import { useState } from "react";
import type { ReinClient } from "@/lib/client/client";
import { clientOwner } from "@/lib/keptHost";
import { useApp } from "@/lib/store/appStore";
import type { Owner } from "./pageMemory";

const isOther = (before: string | null, now: string | null) =>
  before !== null && now !== null && before !== now;

/**
 * Whose the Pull requests or the Issues page is, and which visit of it this is: a
 * page begins afresh with the next one. That is so for another computer in front,
 * and for another daemon that answers at the same address. Two of those can have
 * the same host id, so the app's own name for the computer counts as well
 * (ADR-323). What nobody knows yet decides nothing.
 *
 * `perClient`: another client begins a visit of its own. Without it a client that
 * was replaced for the same computer (a sign-in, a pairing) keeps the page, and
 * what that computer goes by from then on is only noted.
 */
export function useVisit(client: ReinClient, perClient: boolean): { owner: Owner; key: string } {
  const machine = useApp((state) => state.focus);
  const host = useApp((state) => state.localHostId) ?? null;
  const computer = useApp(() => clientOwner(client));
  const [at, setAt] = useState({ client, host, computer, visit: 0 });
  const isNew = at.client !== client;
  const isNext =
    (isNew && perClient) || isOther(at.host, host) || (!isNew && isOther(at.computer, computer));
  const next = {
    client,
    host: host ?? (isNext ? null : at.host),
    computer: computer ?? (isNew || isNext ? null : at.computer),
  };
  if (isNew || next.host !== at.host || next.computer !== at.computer) {
    setAt({ ...next, visit: isNext ? at.visit + 1 : at.visit });
  }
  return { owner: { machine, host, computer }, key: `${machine ?? ""}:${at.visit}` };
}
