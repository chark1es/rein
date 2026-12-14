/**
 * What the load notice shows, and hiding it on this device (ADR-140).
 *
 * Pure: the store and the notice pass in the clock and the saved hides.
 *
 * A hide covers one computer's one kind of problem at the level it had. It
 * lasts an hour, until tomorrow morning, or until the problem clears: the
 * daemon dates each problem (`since`), so a problem that clears and comes
 * back has a new date and shows again. A worse level always shows again.
 */

import type { HostLoad, LoadLevel } from "@/gen";
import type { MachineKey } from "@/lib/store/machines";

/** What a warning is about (the daemon's `LoadKind`). */
export type LoadKind = "memory" | "disk" | "cpu";

export const LOAD_KINDS: readonly LoadKind[] = ["memory", "disk", "cpu"];

const RANK: Record<LoadLevel, number> = { none: 0, elevated: 1, severe: 2 };

/** One computer's one problem, hidden on this device. */
export type LoadDismissal = {
  machine: MachineKey;
  kind: LoadKind;
  /** The level it had when hidden: a worse one shows again. */
  level: LoadLevel;
  /** When the problem began, as the daemon said; null if it did not say. */
  since: string | null;
  /** When it may show again, in epoch ms; null hides it until it clears. */
  until: number | null;
};

export type LoadHide = "untilClear" | "hour" | "tomorrow";

const HOUR_MS = 60 * 60 * 1000;

/** A computer's problems that the notice shows. */
export type LoadTarget = {
  machine: MachineKey;
  load: HostLoad;
  kinds: LoadKind[];
};

/** `kind`'s level on `load`. */
export function levelOf(load: HostLoad, kind: LoadKind): LoadLevel {
  return load[kind];
}

/** When `kind`'s problem began, or null. */
export function sinceOf(load: HostLoad, kind: LoadKind): string | null {
  return load.since?.[kind] ?? null;
}

function hides(
  dismissal: LoadDismissal,
  machine: MachineKey,
  load: HostLoad,
  kind: LoadKind,
  now: number,
): boolean {
  if (dismissal.machine !== machine || dismissal.kind !== kind) return false;
  if (RANK[levelOf(load, kind)] > RANK[dismissal.level]) return false;
  return dismissal.until === null ? dismissal.since === sinceOf(load, kind) : now < dismissal.until;
}

/** The problems on `load` that are not hidden, most actionable first. */
export function shownKinds(
  dismissals: readonly LoadDismissal[],
  machine: MachineKey,
  load: HostLoad,
  now: number,
): LoadKind[] {
  return LOAD_KINDS.filter(
    (kind) =>
      levelOf(load, kind) !== "none" &&
      !dismissals.some((dismissal) => hides(dismissal, machine, load, kind, now)),
  );
}

/** Every computer with something to show, worst first, then by name order given. */
export function loadTargets(
  loads: Readonly<Record<MachineKey, HostLoad>>,
  dismissals: readonly LoadDismissal[],
  now: number,
): LoadTarget[] {
  const targets: LoadTarget[] = [];
  for (const [machine, load] of Object.entries(loads)) {
    const kinds = shownKinds(dismissals, machine, load, now);
    if (kinds.length > 0) targets.push({ machine, load, kinds });
  }
  return targets.sort((left, right) => worstRank(right) - worstRank(left));
}

function worstRank(target: LoadTarget): number {
  return Math.max(...target.kinds.map((kind) => RANK[levelOf(target.load, kind)]));
}

/** The problem the notice is titled by: the worst level, memory before disk before CPU. */
export function headline(
  targets: readonly LoadTarget[],
): { kind: LoadKind; level: LoadLevel } | null {
  let best: { kind: LoadKind; level: LoadLevel } | null = null;
  for (const target of targets) {
    for (const kind of target.kinds) {
      const level = levelOf(target.load, kind);
      if (best === null || RANK[level] > RANK[best.level]) best = { kind, level };
    }
  }
  return best;
}

/** 9:00 on the next local day. */
export function tomorrowMorning(now: number): number {
  const date = new Date(now);
  date.setDate(date.getDate() + 1);
  date.setHours(9, 0, 0, 0);
  return date.getTime();
}

/**
 * Hides what the notice showed (not recomputed: a hide expiring between the
 * render and the press would hide a problem the person never saw), and drops
 * hides that no longer hide anything.
 */
export function hideLoad(
  dismissals: readonly LoadDismissal[],
  targets: readonly LoadTarget[],
  hide: LoadHide,
  now: number,
): LoadDismissal[] {
  const added: LoadDismissal[] = targets.flatMap((target) =>
    target.kinds.map((kind) => {
      const since = sinceOf(target.load, kind);
      return {
        machine: target.machine,
        kind,
        level: levelOf(target.load, kind),
        since,
        until:
          hide === "tomorrow"
            ? tomorrowMorning(now)
            : hide === "hour" || since === null
              ? now + HOUR_MS
              : null,
      };
    }),
  );
  const replaced = (dismissal: LoadDismissal) =>
    added.some((next) => next.machine === dismissal.machine && next.kind === dismissal.kind);
  return [
    ...dismissals.filter(
      (dismissal) => !replaced(dismissal) && (dismissal.until === null || now < dismissal.until),
    ),
    ...added,
  ];
}

/**
 * Hides that can still hide something, given what each computer says now:
 * a hide until a problem clears ends once that computer reports it cleared.
 * Computers this device does not hear from keep theirs.
 */
export function pruneDismissals(
  dismissals: readonly LoadDismissal[],
  loads: Readonly<Record<MachineKey, HostLoad>>,
  now: number,
): LoadDismissal[] {
  return dismissals.filter((dismissal) => {
    if (dismissal.until !== null) return now < dismissal.until;
    const load = loads[dismissal.machine];
    if (!load) return true;
    return sinceOf(load, dismissal.kind) === dismissal.since;
  });
}

const STORAGE_KEY = "rein.loadNotice.hidden";

function isDismissal(value: unknown): value is LoadDismissal {
  if (typeof value !== "object" || value === null) return false;
  const entry = value as Record<string, unknown>;
  return (
    typeof entry.machine === "string" &&
    (LOAD_KINDS as readonly unknown[]).includes(entry.kind) &&
    (entry.level === "elevated" || entry.level === "severe" || entry.level === "none") &&
    (entry.since === null || typeof entry.since === "string") &&
    (entry.until === null || typeof entry.until === "number")
  );
}

/** This device's hides; empty when storage is unavailable or unreadable. */
export function readDismissals(
  storage: Pick<Storage, "getItem"> | null = safeStorage(),
): LoadDismissal[] {
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter(isDismissal) : [];
  } catch {
    return [];
  }
}

export function writeDismissals(
  dismissals: readonly LoadDismissal[],
  storage: Pick<Storage, "setItem"> | null = safeStorage(),
): void {
  try {
    storage?.setItem(STORAGE_KEY, JSON.stringify(dismissals));
  } catch {
    // A full or blocked storage keeps the hide for this session only.
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}
