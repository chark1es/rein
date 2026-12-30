/**
 * Harness update and install logs, kept apart from the live sessions that
 * stream them (ADR-161).
 *
 * A machine's controller in Settings → Harnesses closes once nothing needs
 * it, and the sidebar pill or the machines table may report a run after the
 * page that streamed it is gone. What each run printed and how it ended stays
 * here, a bounded number of runs, until it is dismissed or the account is
 * left. A controller that opens again starts from it.
 */

import type { HarnessKind } from "@/gen";
import { dropWithOwner, ownedKey, pageOwner } from "@/lib/store/pageOwner";

import type { HarnessResult } from "./harnessStore";

export type HarnessRunKind = "update" | "install";

export type HarnessLog = {
  kind: HarnessRunKind;
  lines: string[];
  /** How it ended; `null` while it runs or when its end was not heard. */
  result: HarnessResult | null;
};

/** Runs kept, across machines; the oldest ended ones go first. */
export const MAX_LOGS = 24;
/** Lines kept per run. */
export const MAX_LOG_LINES = 200;

const logs = new Map<string, HarnessLog>();
dropWithOwner(logs);

/** What the keys of one machine's runs begin with: the computer it leads to now. */
const prefixOf = (machine: string): string => `${ownedKey(pageOwner(machine), machine)}\u0000`;

function keyOf(machine: string, harness: HarnessKind): string {
  return `${prefixOf(machine)}${harness}`;
}

function trim(): void {
  if (logs.size <= MAX_LOGS) return;
  for (const [key, log] of logs) {
    if (logs.size <= MAX_LOGS) return;
    if (log.result !== null) logs.delete(key);
  }
  // Every one still runs: the oldest goes anyway.
  for (const key of logs.keys()) {
    if (logs.size <= MAX_LOGS) return;
    logs.delete(key);
  }
}

/** A run of `kind` started: its log starts empty. */
export function logStarted(machine: string, harness: HarnessKind, kind: HarnessRunKind): void {
  const key = keyOf(machine, harness);
  logs.delete(key);
  logs.set(key, { kind, lines: [], result: null });
  trim();
}

/** One line of a run's output. */
export function logLine(
  machine: string,
  harness: HarnessKind,
  kind: HarnessRunKind,
  line: string,
): void {
  const key = keyOf(machine, harness);
  const log = logs.get(key);
  if (!log || log.kind !== kind || log.result !== null) {
    logStarted(machine, harness, kind);
  }
  const current = logs.get(key);
  if (!current) return;
  logs.set(key, { ...current, lines: [...current.lines, line].slice(-MAX_LOG_LINES) });
}

/** How a run ended. */
export function logFinished(
  machine: string,
  harness: HarnessKind,
  kind: HarnessRunKind,
  result: HarnessResult,
): void {
  const key = keyOf(machine, harness);
  const log = logs.get(key);
  logs.delete(key);
  logs.set(key, { kind, lines: log?.kind === kind ? log.lines : [], result });
  trim();
}

/** One machine's run of `harness`, if one is kept. */
export function harnessLog(machine: string, harness: HarnessKind): HarnessLog | undefined {
  return logs.get(keyOf(machine, harness));
}

/** Every kept run on one machine. */
export function logsOn(machine: string): Partial<Record<HarnessKind, HarnessLog>> {
  const prefix = prefixOf(machine);
  const found: Partial<Record<HarnessKind, HarnessLog>> = {};
  for (const [key, log] of logs) {
    if (key.startsWith(prefix)) found[key.slice(prefix.length) as HarnessKind] = log;
  }
  return found;
}

/** The log was read and closed. */
export function dismissHarnessLog(machine: string, harness: HarnessKind): void {
  logs.delete(keyOf(machine, harness));
}

/** Leaving the account, and tests. */
export function clearHarnessLogs(): void {
  logs.clear();
}
