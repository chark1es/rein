/**
 * How far one daemon's clock runs from this device's (T3's server clock
 * offset, `clock.ts`).
 *
 * A daemon stamps times on its own clock: when a turn started, when a message
 * arrived. This device compares them with its own `Date.now()`, and the two
 * clocks need not agree. A WSL or VM clock lags after its host slept, and a
 * phone's clock can be minutes off. Comparing across them misreads every
 * daemon time: a message's age, or whether a turn is still about to start.
 *
 * The hello carries the daemon's `now` (`daemon_now`); `record` turns it into
 * an offset, and `toDaemon` moves this device's time onto the daemon's clock.
 * A daemon time that arrives later "from the future" raises the offset
 * (`observe`): a lagging clock that caught up after the host woke is
 * corrected without waiting for the next hello. An older daemon says nothing
 * of its clock, and its times are compared on this device's, as before.
 */

/** One reading of the daemon's clock, taken from a request and its answer. */
export type DaemonClockSample = {
  /** The daemon's clock when it answered, or `undefined` when it did not say. */
  daemonNowMs: number | undefined;
  /** This device's clock when the request was sent. */
  requestedAtMs: number;
  /** This device's clock when the answer arrived. */
  receivedAtMs: number;
};

/**
 * The daemon stamped `daemonNowMs` between the request and its answer, so the
 * offset lies within that window. The one nearest 0 is kept: clocks that
 * agree read as 0, rather than every daemon time shifting by network latency.
 * `null` when the daemon did not say.
 */
export function offsetFromSample(sample: DaemonClockSample): number | null {
  const { daemonNowMs, requestedAtMs, receivedAtMs } = sample;
  if (daemonNowMs === undefined || !Number.isFinite(daemonNowMs)) return null;
  if (daemonNowMs > receivedAtMs) return daemonNowMs - receivedAtMs;
  if (daemonNowMs < requestedAtMs) return daemonNowMs - requestedAtMs;
  return 0;
}

export class DaemonClock {
  /** Milliseconds the daemon's clock runs ahead of this device's; `null` when unknown. */
  private offsetMs: number | null = null;

  /** Takes a new reading. One without the daemon's time forgets the offset. */
  record(sample: DaemonClockSample): void {
    this.offsetMs = offsetFromSample(sample);
  }

  /**
   * A time the daemon stamped as it happened is never in its own future, so
   * it is a lower bound on the daemon's clock: an offset that would put the
   * daemon behind it is raised to it. A clock that already agrees is not
   * moved. Only live times count; a replayed one may predate a correction.
   *
   * This only ever raises the offset. A daemon clock that steps back (NTP
   * correcting a fast clock) keeps reading ahead until the next hello, which
   * is the only thing that lowers it.
   */
  observe(daemonMs: number, receivedAtMs: number): void {
    if (this.offsetMs === null || !Number.isFinite(daemonMs) || !Number.isFinite(receivedAtMs)) {
      return;
    }
    if (receivedAtMs + this.offsetMs >= daemonMs) return;
    this.offsetMs = daemonMs - receivedAtMs;
  }

  /** The offset in milliseconds, 0 while unknown. */
  get offset(): number {
    return this.offsetMs ?? 0;
  }

  /** This device's `clientMs` as the daemon's clock reads it. */
  toDaemon(clientMs: number): number {
    return clientMs + this.offset;
  }
}
