/**
 * Reads the year in review from every connected computer.
 *
 * Each computer is asked through its own client, and only for totals: no
 * thread, folder or account is requested. The requests are the ones the Usage
 * page already makes, so an older daemon answers them too. Nothing read here
 * is stored or sent anywhere.
 */

import { useCallback, useEffect, useMemo, useState } from "react";

import { remoteUsesFixtures, useRemote } from "@/features/remote/remoteStore";
import { removedMachines } from "@/features/remote/removedMachines";
import { type ScopeComputer, scopeComputers } from "@/features/settingsScope/scope";
import type { ClientRequest, ProtoError, UsageReport } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { clientFor, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

import { type ComputerYear, computerYear, yearRange } from "./recapData";

/** How far back the year picker looks. */
const MAX_YEARS_BACK = 10;

type UsageQuery = Extract<ClientRequest, { type: "get_usage" }>;

const LEDGER = {
  type: "get_usage",
  scope: "global",
  scope_id: null,
  series_group_by: null,
  include_children: false,
} as const;

async function report(
  client: ReinClient,
  query: Pick<UsageQuery, "range" | "group_by" | "bucket" | "merge_models">,
): Promise<UsageReport> {
  const response = await client.request({ ...LEDGER, ...query });
  if (response.type !== "usage_report") {
    // i18n-ignore-next-line: only a bug answers with another type
    throw new Error("get_usage answered with another response");
  }
  return response.report;
}

/** Models hidden from Usage there; none on a daemon too old to hide any. */
async function readHidden(client: ReinClient): Promise<string[]> {
  try {
    const response = await client.request({ type: "get_usage_prices" });
    return response.type === "usage_prices" ? (response.prices.hidden ?? []) : [];
  } catch (error) {
    if (clientSource(toProtoError(error))?.kind === "usagePricesUnsupported") return [];
    // Which models are hidden is not known, so their names could end up in a
    // shared picture: the computer counts as not read instead.
    throw error;
  }
}

/** One computer's year. */
export async function readComputerYear(client: ReinClient, year: number): Promise<ComputerYear> {
  const range = yearRange(year);
  const [byHarness, byModel, hidden] = await Promise.all([
    report(client, { range, group_by: "harness", bucket: "day" }),
    report(client, { range, group_by: "model", bucket: null, merge_models: true }),
    readHidden(client),
  ]);
  return computerYear(year, byHarness, byModel, hidden);
}

/** The first year with a turn in one computer's ledger, `latest` when none is older. */
export async function readEarliestYear(client: ReinClient, latest: number): Promise<number> {
  let first = latest - MAX_YEARS_BACK;
  let last = latest;
  // Most ledgers cover just the current year. Probe it first, then bisect
  // the remaining range instead of waiting for one round trip per past year.
  while (first < last) {
    const year = last === latest ? latest : Math.ceil((first + last) / 2);
    const before = await report(client, {
      range: { since: null, until: yearRange(year).since },
      group_by: "none",
      bucket: null,
    });
    if (before.totals.turns === 0) first = year;
    else last = year - 1;
  }
  return first;
}

export type YearRead =
  | { status: "reading" }
  | { status: "ready"; data: ComputerYear }
  | { status: "failed"; error: ProtoError };

export type YearReads = Readonly<Record<string, YearRead>>;

export function readId(key: MachineKey, year: number): string {
  return `${year}:${key}`;
}

/** What each computer in scope adds to the year on screen. */
export type ReadStatus = {
  /** Read, so counted; one that went offline since keeps what it said. */
  counted: Array<{ computer: ScopeComputer; data: ComputerYear }>;
  reading: ScopeComputer[];
  offline: ScopeComputer[];
  failed: ScopeComputer[];
};

export function readStatus(
  computers: readonly ScopeComputer[],
  reads: YearReads,
  year: number,
): ReadStatus {
  const status: ReadStatus = { counted: [], reading: [], offline: [], failed: [] };
  for (const computer of computers) {
    const read = reads[readId(computer.key, year)];
    if (read?.status === "ready") status.counted.push({ computer, data: read.data });
    else if (!computer.online) status.offline.push(computer);
    else if (read?.status === "failed") status.failed.push(computer);
    else status.reading.push(computer);
  }
  return status;
}

/**
 * One entry per computer: one reached two ways (its own socket and the
 * account's relay, say) has one ledger, which must not be added twice.
 */
export function uniqueComputers(computers: readonly ScopeComputer[]): ScopeComputer[] {
  const bySeed = new Map<string, ScopeComputer>();
  for (const computer of computers) {
    const known = bySeed.get(computer.seed);
    if (!known || (!known.online && computer.online)) bySeed.set(computer.seed, computer);
  }
  return [...bySeed.values()];
}

export type RecapComputers = {
  /** Every computer connected on this device, the one in front first. */
  computers: ScopeComputer[];
  /** Names of the account's computers this device does not connect to. */
  unconnected: string[];
};

export function useRecapComputers(): RecapComputers {
  // Compared as text: the store changes with every streamed token, and this
  // list only when a computer comes, goes or is renamed.
  const signature = useApp((state) => JSON.stringify(uniqueComputers(scopeComputers(state))));
  const account = useRemote((state) => state.machines);
  return useMemo(() => {
    const computers = JSON.parse(signature) as ScopeComputer[];
    const connected = new Set(computers.map((computer) => computer.seed));
    const removed = removedMachines();
    // The demo's one daemon stands in for every computer it lists.
    const unconnected = remoteUsesFixtures()
      ? []
      : account
          .filter((machine) => !connected.has(machine.id) && !removed.has(machine.id))
          .map((machine) => machine.name);
    return { computers, unconnected };
  }, [signature, account]);
}

function onlineKeys(computers: readonly ScopeComputer[]): string {
  return computers
    .filter((computer) => computer.online)
    .map((computer) => computer.key)
    .join("\n");
}

function keysOf(online: string): MachineKey[] {
  return online === "" ? [] : online.split("\n");
}

/** Reads `year` from every online computer, again when one connects or on `retry`. */
export function useYearReads(
  computers: readonly ScopeComputer[],
  year: number,
): { reads: YearReads; retry: () => void } {
  const [reads, setReads] = useState<YearReads>({});
  const [attempt, setAttempt] = useState(0);
  const online = onlineKeys(computers);

  useEffect(() => {
    // Read again on every retry.
    void attempt;
    let current = true;
    for (const key of keysOf(online)) {
      const client = clientFor(key);
      if (!client) continue;
      const id = readId(key, year);
      // A figure already read stays on screen until its new one arrives, and
      // when the new read fails.
      const settle = (next: YearRead) =>
        setReads((all) =>
          next.status !== "ready" && all[id]?.status === "ready" ? all : { ...all, [id]: next },
        );
      settle({ status: "reading" });
      readComputerYear(client, year).then(
        (data) => {
          // An answer through a replaced client may be about another computer.
          if (current && clientFor(key) === client) settle({ status: "ready", data });
        },
        (error: unknown) => {
          if (current && clientFor(key) === client) {
            settle({ status: "failed", error: toProtoError(error) });
          }
        },
      );
    }
    return () => {
      current = false;
    };
  }, [online, year, attempt]);

  return { reads, retry: useCallback(() => setAttempt((count) => count + 1), []) };
}

/** The first year any online computer has a turn in; null until one says. */
export function useEarliestYear(
  computers: readonly ScopeComputer[],
  latest: number,
): number | null {
  const [earliest, setEarliest] = useState<number | null>(null);
  const online = onlineKeys(computers);
  useEffect(() => {
    let current = true;
    setEarliest(null);
    for (const key of keysOf(online)) {
      const client = clientFor(key);
      if (!client) continue;
      readEarliestYear(client, latest).then(
        (year) => {
          if (current && clientFor(key) === client) {
            setEarliest((known) => (known === null ? year : Math.min(known, year)));
          }
        },
        // The picker then offers fewer years; the year on screen says what failed.
        () => undefined,
      );
    }
    return () => {
      current = false;
    };
  }, [online, latest]);
  return earliest;
}
