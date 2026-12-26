/**
 * Which of a project's computers has the most room for a new thread.
 *
 * Pure: the caller passes what each computer last said and decides what is
 * too old to pass.
 */

import type { LoadLevel, MachineCapacity } from "@/gen";
import type { MachineKey } from "@/lib/store/machines";

export type Candidate = {
  machine: MachineKey;
  /** What it said, while that is recent; null when it is not known. */
  capacity: MachineCapacity | null;
  /** Its worst load warning now, which it sends as it changes. */
  warning: LoadLevel;
  preferred: boolean;
};

const GIB = 1024 ** 3;
/** Free memory and free cores that count as half of plenty. */
const HALF_MEMORY = 8 * GIB;
const HALF_CORES = 4;
/** A figure the computer's system does not give counts as middling. */
const UNKNOWN_ROOM = 0.5;
/**
 * Computers this close are equal, and the usual one is kept: load moves all
 * the time, and a project should not change computers over a small part.
 */
const CLOSE = 0.1;

/** Cores not in use: the busier of the load average and the idle time. */
export function freeCores(capacity: MachineCapacity): number | null {
  const { cpu_cores: cores, cpu_load_per_core: load, cpu_idle: idle } = capacity;
  if (cores === undefined) return null;
  const readings = [
    ...(load === undefined ? [] : [cores * (1 - load)]),
    ...(idle === undefined ? [] : [cores * idle]),
  ];
  if (readings.length === 0) return null;
  return Math.max(0, Math.min(cores, ...readings));
}

/**
 * Room for work, from 0 to 1: the scarcer of memory and CPU, since an agent
 * needs both. Absolute amounts, so a large computer half in use still beats
 * a small idle one.
 */
export function roomOf(capacity: MachineCapacity): number {
  const memory = capacity.memory_available_bytes;
  const cores = freeCores(capacity);
  return Math.min(
    memory === undefined ? UNKNOWN_ROOM : memory / (memory + HALF_MEMORY),
    cores === null ? UNKNOWN_ROOM : cores / (cores + HALF_CORES),
  );
}

/**
 * Lower is better. A computer whose room is not known comes after every one
 * that is known to have some, and before one that is nearly out.
 */
function tier({ capacity, warning }: Candidate): number {
  if (warning === "severe") return 3;
  if (capacity === null) return 2;
  return warning === "elevated" ? 1 : 0;
}

/**
 * The computer to start on, or null with no candidates. `candidates` come in
 * the usual order (ADR-134), which decides whenever room does not: nothing
 * known about any of them, or too little between them.
 */
export function pickMachine(candidates: readonly Candidate[]): MachineKey | null {
  if (candidates.length === 0) return null;
  const best = Math.min(...candidates.map(tier));
  const usable = candidates.filter((candidate) => tier(candidate) === best);
  const preferred = usable.filter((candidate) => candidate.preferred);
  const ranked = (preferred.length > 0 ? preferred : usable).map((candidate) => ({
    machine: candidate.machine,
    room: candidate.capacity === null ? 0 : roomOf(candidate.capacity),
  }));
  const most = Math.max(...ranked.map((entry) => entry.room));
  return ranked.find((entry) => most - entry.room <= CLOSE)?.machine ?? null;
}
