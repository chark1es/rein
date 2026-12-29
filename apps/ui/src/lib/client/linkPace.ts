/**
 * Pacing for a relay path over a slow or patchy link (ADR-293).
 *
 * The engine in `rein-transport-wasm` retransmits after 250 ms and fails a
 * relay path whose ping goes unanswered for 4 s. A WebSocket never loses or
 * reorders what it carries, so on a link with a second of delay those timers
 * only send copies, and a ping queued behind a download fails a working path.
 *
 * The engine reads no clock of its own: the adapter passes the time into every
 * call. So on a relay path the adapter slows that clock to suit the link, and
 * decides for itself, in real time, when the path has stopped answering. Direct
 * and Tailscale paths, and a relay that answers quickly, run on real time.
 */

/** The engine's retransmit timeout (`EngineConfig::rto_ms`). */
const ENGINE_RTO_MS = 250;
/** Maximum engine delay before a bare acknowledgement is due. */
const ENGINE_ACK_DELAY_MS = 40;
/** Silence after which the engine pings an active relay path. */
const ENGINE_IDLE_PING_MS = 1_333;
/** How long the engine lets an active relay path stay silent. */
const RELAY_SILENCE_MS = 4_000;
/** The most engine time one call may add on a relay path: more means this device slept. */
const MAX_STEP_MS = 2_000;
/** A gap between calls that means the same. Ticks come every second while an answer is due. */
const SLEPT_MS = 5_000;

/** How long evidence of a poor link lasts after it was last seen. */
const TROUBLE_MS = 120_000;
/** A round trip this long or longer is a slow link. */
export const SLOW_RTT_MS = 400;
/** An answer or a new socket that takes this long is one too. */
export const LATE_MS = 2_500;

/** How long a slow link has to answer before its path is given up. */
const SLOW_ANSWER_MS = 10_000;
/** The first 64 KiB can take over 8 s even on a low-latency link. */
const FIRST_BULK_MS = 15_000;
/** Extra room for a slow download or traffic ahead on the shared socket. */
const CONGESTED_ANSWER_MS = 25_000;

/** A packet this big is part of a download. */
const BULK_BYTES = 4_096;
/** Unsent bytes that mean the link, not the browser, is holding them. */
const BACKLOG_BYTES = 4_096;
/** At 64 kbit/s even 2 KiB can outlast the first retry. */
const BULK_WRITE_BYTES = 2_048;
/** Serialization time at 64 kbit/s including framing overhead. */
export function relayDrainMs(bytes: number): number {
  return bytes >= BULK_WRITE_BYTES ? Math.min(CONGESTED_ANSWER_MS, Math.ceil(bytes / 7)) : 0;
}

/** Bytes per millisecond below which a download can hold up a pong for seconds. */
const SLOW_BULK_RATE = 400;

/** What this device's relay link has been like lately, for every session. */
export class LinkQuality {
  /** A socket heard only on the old network has to prove itself again. */
  network = 0;

  private readonly handoffs = new WeakSet<Event>();
  private handoffAt = Number.NEGATIVE_INFINITY;

  networkChanged(event?: Event): void {
    // Every machine hears the same event. A replacement dial can already
    // exist by the time the next listener runs. Browsers can also announce
    // one handoff through online and connection.change in quick succession.
    if (event) {
      if (this.handoffs.has(event)) return;
      this.handoffs.add(event);
      const now = Date.now();
      if (now >= this.handoffAt && now - this.handoffAt < 250) return;
      this.handoffAt = now;
    }
    this.network++;
    // Keep recent trouble across a flap, but discard the old RTT.
    this.rtts.clear();
  }

  private troubledAt: number | null = null;
  private readonly rtts = new Map<symbol, { ms: number; at: number }>();

  /** A late answer, a slow dial or a path that went silent. */
  noteTrouble(): void {
    this.troubledAt = Date.now();
  }

  noteRtt(path: symbol, ms: number): void {
    this.rtts.set(path, { ms, at: Date.now() });
  }

  forget(path: symbol): void {
    this.rtts.delete(path);
  }

  /** Whether to wait longer, and send less, than a good link needs. */
  get weak(): boolean {
    const rtt = this.recentRtt;
    return recent(this.troubledAt) || (rtt !== null && rtt >= SLOW_RTT_MS) || reportedSlow();
  }

  /** `factor` round trips, within limits; `unknown` when a weak link has no measurement. */
  wait(factor: number, min: number, max: number, unknown: number): number {
    const rtt = this.recentRtt;
    if (rtt === null) return this.weak ? unknown : min;
    return Math.min(max, Math.max(min, this.weak ? unknown : min, Math.round(rtt * factor)));
  }

  private get recentRtt(): number | null {
    // Delay to a distant machine is not a lower bound for its neighbours.
    let best: number | null = null;
    for (const [path, sample] of this.rtts) {
      if (!recent(sample.at)) this.rtts.delete(path);
      else best = Math.min(best ?? Infinity, sample.ms);
    }
    return best;
  }
}

function recent(at: number | null): boolean {
  if (at === null) return false;
  const age = Date.now() - at;
  return age >= 0 && age < TROUBLE_MS;
}

/** The browser's own estimate, where it has one. */
export function reportedSlow(): boolean {
  if (typeof navigator === "undefined") return false;
  type Hints = { effectiveType?: string; downlink?: number };
  const link = (navigator as Navigator & { connection?: Hints }).connection;
  return (
    link?.effectiveType === "slow-2g" ||
    link?.effectiveType === "2g" ||
    link?.effectiveType === "3g" ||
    (link?.downlink !== undefined && link.downlink > 0 && link.downlink <= 1)
  );
}

/** The one relay link of this device. */
export const relayLink = new LinkQuality();

type Anchor = { real: number; engine: number; rate: number };

/** Engine time as a function of real time, and back. */
class EngineClock {
  private anchors: Anchor[] = [{ real: 0, engine: 0, rate: 1 }];

  private get last(): Anchor {
    return this.anchors[this.anchors.length - 1] as Anchor;
  }

  at(real: number): number {
    const { real: from, engine, rate } = this.last;
    // Exact, not merely close, while the clock was never slowed.
    return rate === 1 ? real - (from - engine) : engine + (real - from) * rate;
  }

  /** When engine time reaches `engine` at the current rate. */
  realAt(engine: number): number {
    const last = this.last;
    if (last.rate === 1) return engine + (last.real - last.engine);
    return last.real + (engine - last.engine) / last.rate;
  }

  setRate(real: number, rate: number): void {
    if (this.last.rate !== rate) this.anchor({ real, engine: this.at(real), rate });
  }

  /** Continues from `engine` instead of what would have passed. */
  resumeAt(real: number, engine: number): void {
    this.anchor({ real, engine, rate: this.last.rate });
  }

  /** How long the last `span` of engine time took. */
  realSpan(span: number, real: number): number {
    const target = this.at(real) - span;
    for (let index = this.anchors.length - 1; index >= 0; index -= 1) {
      const anchor = this.anchors[index] as Anchor;
      if (target >= anchor.engine || index === 0) {
        return real - (anchor.real + (target - anchor.engine) / anchor.rate);
      }
    }
    return span;
  }

  private anchor(next: Anchor): void {
    this.anchors.push(next);
    if (this.anchors.length > 64) this.anchors.shift();
  }
}

/** What the adapter knows after each call into the engine. */
export type PaceInput = {
  /** The engine's next deadline, in engine time. */
  deadline: number | undefined;
  /** Actual bytes written to the active relay in this flush, including replays. */
  written?: number;
  /** Estimated serialization delay of earlier writes when this path last sent. */
  aheadMs?: number;
  /** Bytes the active path's socket has not sent yet. */
  buffered: number;
  /** No path is active and a relay path is being dialed. */
  dialing: boolean;
};

/** One transport's engine clock, and the health of its active relay path. */
export class RelayPace {
  private readonly clock = new EngineClock();
  private readonly path = Symbol();
  private lateAt: number | null = null;
  private lastReal = 0;
  private lastEngine = 0;
  /** The active path is a relay path. */
  private relay = false;
  private heardAt = 0;
  private heardEngine = 0;
  /** The engine has a ping in flight. */
  private asked = false;
  /** The engine holds data the daemon has not acknowledged. */
  private unacked = false;
  /** Since when an answer is due and nothing has arrived. */
  private awaitingSince: number | null = null;
  /** Fixed when the probe joins its socket queue. Later writes cannot renew it. */
  private behindUntil = 0;
  /** A wake asked for a quick answer. */
  private waking = false;
  /** Hold the first retry until this channel's original writes have drained. */
  private upload: { ceiling: number; since: number; buffered: number } | null = null;
  private uploadUntil = 0;
  private uploadAt = Number.NEGATIVE_INFINITY;
  private bulkAt = Number.NEGATIVE_INFINITY;
  private pendingReads = 0;
  private streamUntil = 0;
  private bulkWallTime: number | undefined;
  private stalledAt = Number.NEGATIVE_INFINITY;
  private refreshedAt = Number.NEGATIVE_INFINITY;
  private burst = { from: 0, bytes: 0, slow: false };
  private rawRtt: number | null = null;
  private rtt: number | null = null;

  constructor(
    private readonly link: LinkQuality = relayLink,
    private readonly siblingBulk: () => boolean = () => false,
  ) {}

  /** The time to give the engine now. */
  now(real: number): number {
    let engine = this.clock.at(real);
    if (this.relay) {
      // While this device slept the link was not asked anything: neither the
      // engine nor `gaveUp` may hold that silence against it.
      const ceiling = Math.min(this.lastEngine + MAX_STEP_MS, this.upload?.ceiling ?? Infinity);
      if (engine > ceiling) {
        engine = ceiling;
        this.clock.resumeAt(real, engine);
      }
      if (this.awaitingSince !== null && real - this.lastReal > SLEPT_MS) {
        this.awaitingSince = real;
      }
    }
    this.lastReal = real;
    this.lastEngine = engine;
    return engine;
  }

  /** The active path changed. */
  activate(relay: boolean, real: number): void {
    const engine = this.now(real);
    this.link.forget(this.path);
    this.relay = relay;
    this.heardAt = real;
    this.heardEngine = engine;
    this.asked = false;
    this.awaitingSince = null;
    this.behindUntil = 0;
    this.waking = false;
    this.upload = null;
    this.uploadUntil = 0;
    this.uploadAt = Number.NEGATIVE_INFINITY;
    this.bulkAt = Number.NEGATIVE_INFINITY;
    this.bulkWallTime = undefined;
    this.burst = { from: 0, bytes: 0, slow: false };
    this.rawRtt = null;
    this.rtt = null;
  }

  /** A thread reply can span many records. File replies instead name a
   * stream whose first record follows the reply on the same path. */
  expectBulk(): (stream: boolean) => void {
    this.pendingReads += 1;
    return (stream) => {
      this.pendingReads -= 1;
      if (stream) this.streamUntil = this.lastReal + FIRST_BULK_MS;
    };
  }

  expectingBulk(real: number): boolean {
    return (
      this.pendingReads > 0 ||
      real < this.streamUntil ||
      (real - this.bulkAt < FIRST_BULK_MS && this.weak)
    );
  }

  /** An application frame went to the engine. */
  sent(bytes = 0): void {
    this.unacked = true;
    // A short ping cannot establish upload bandwidth. Protect partial
    // chunks even before the first slow response.
    if (this.relay && bytes >= BULK_WRITE_BYTES) {
      // A browser can hand bytes to the OS well before they reach the wire.
      // At 64 kbit/s allow eight bytes/ms plus framing, then one round
      // trip for the acknowledgement. Pipelined writes share that margin.
      const margin = Math.max(1_000, this.rtt ?? 0) + 250;
      this.uploadUntil = Math.min(
        this.lastReal + CONGESTED_ANSWER_MS,
        Math.max(this.lastReal + margin, this.uploadUntil) + relayDrainMs(bytes),
      );
    }
  }

  /** The active path was probed for a wake and must answer soon. */
  woke(real: number): void {
    if (!this.relay || this.waking) return;
    this.waking = true;
    this.asked = true;
    this.awaitingSince = real;
  }

  /** The engine accepted a packet from the active path. */
  heard(real: number, bytes: number): void {
    if (!this.relay) return;
    if (this.awaitingSince !== null && real - this.awaitingSince > LATE_MS) {
      this.lateAt = Date.now();
    }
    this.heardAt = real;
    // The engine suppresses unchanged integer RTT reports. Authenticated
    // traffic still confirms that the path providing this estimate is live.
    if (this.rtt !== null && real - this.refreshedAt >= TROUBLE_MS / 2) {
      this.link.noteRtt(this.path, this.rtt);
      this.refreshedAt = real;
    }
    this.heardEngine = this.now(real);
    this.awaitingSince = null;
    this.behindUntil = 0;
    this.waking = false;
    if (bytes < BULK_BYTES) {
      // Perhaps the pong. `settle` says so if the ping is still out.
      this.asked = false;
      return;
    }
    if (real - this.bulkAt > CONGESTED_ANSWER_MS) {
      this.burst = { from: real, bytes: 0, slow: false };
    } else {
      this.burst.bytes += bytes;
      const took = real - this.burst.from;
      if (took >= 500) this.burst.slow = this.burst.bytes / took < SLOW_BULK_RATE;
      if (took >= 5_000) this.burst = { from: real, bytes: 0, slow: this.burst.slow };
    }
    this.bulkAt = real;
    this.bulkWallTime = Date.now();
  }

  get lastBulkAt(): number | undefined {
    return this.bulkWallTime;
  }

  /** Reads what the engine is waiting for, and sets the clock to suit it. */
  settle(real: number, input: PaceInput): void {
    const engine = this.now(real);
    if (!this.relay) {
      // A dial over a poor link can take longer than the engine's 10 s.
      this.clock.setRate(real, input.dialing && this.link.weak ? 0.5 : 1);
      return;
    }
    const { deadline, buffered, written = 0 } = input;
    if (written >= BULK_WRITE_BYTES) this.sent(written);
    if (deadline !== undefined) {
      if (this.unacked && deadline > engine + ENGINE_RTO_MS) this.unacked = false;
      // Without a ping in flight the engine is due one no later than this.
      const idlePing = this.heardEngine + ENGINE_IDLE_PING_MS;
      // A short standby or retransmit deadline may mask the ping's own
      // deadline. After a third of the active timeout a ping is due anyway.
      if (deadline > idlePing + 5 || engine >= idlePing) this.asked = true;
      else if (!this.waking && deadline > idlePing - 5) this.asked = false;
    }
    if (!this.asked && !this.unacked) {
      this.awaitingSince = null;
      this.behindUntil = 0;
    } else if (this.awaitingSince === null) {
      this.awaitingSince = real;
      // bufferedAmount can fall to zero when the OS accepts a write.
      // Snapshot the FIFO prefix once, before any newer traffic can join.
      const ahead = Math.max(input.aheadMs ?? 0, relayDrainMs(buffered));
      if (ahead > 0) {
        const reply = Math.max(RELAY_SILENCE_MS, 2 * (this.rtt ?? 0));
        this.behindUntil = real + Math.min(CONGESTED_ANSWER_MS, ahead + reply);
      }
    }
    if (!this.unacked) this.uploadUntil = 0;
    const draining = buffered >= BACKLOG_BYTES || (this.upload !== null && buffered > 0);
    if (this.unacked && (draining || real < this.uploadUntil)) {
      // Even repeated short ack deadlines cannot clock through the first
      // retransmit. After the first few timed acks the daemon's transport
      // Pings still elicit immediate Pongs with the receive position, even
      // at the ceiling. See ServerSession.send_batch (ADR-293).
      this.upload ??= {
        ceiling: Math.floor(engine) + ENGINE_RTO_MS - ENGINE_ACK_DELAY_MS - 1,
        since: real,
        buffered,
      };
      if (buffered < this.upload.buffered) this.upload.since = real;
      this.upload.buffered = buffered;
      this.uploadAt = real;
    } else {
      this.upload = null;
    }
    // A short deadline immediately after receiving data may be a bare
    // acknowledgement. Let those 40 ms elapse at normal speed, then
    // reevaluate after the tick. Never accelerate a silent path's timeout.
    const ackDue =
      real - this.heardAt <= ENGINE_ACK_DELAY_MS &&
      deadline !== undefined &&
      deadline > engine &&
      deadline <= engine + ENGINE_ACK_DELAY_MS;
    this.clock.setRate(real, ackDue ? 1 : 1 / this.stretch(real));
  }

  /** A faster sibling must not shorten this path's timeouts. */
  get weak(): boolean {
    return (this.rtt ?? 0) >= SLOW_RTT_MS || recent(this.lateAt) || this.link.weak;
  }

  /** A sibling can block a reply without proving this machine is alive. */
  get needsSlack(): boolean {
    return (
      this.weak ||
      (!this.waking &&
        this.awaitingSince !== null &&
        this.lastReal - this.awaitingSince > LATE_MS &&
        (this.siblingBulk() || this.lastReal < this.behindUntil))
    );
  }

  /** How many real milliseconds one engine millisecond takes. */
  private stretch(real: number): number {
    const weak = this.weak;
    let stretch = weak ? 1.5 : 1;
    if (this.upload || (!this.waking && real < this.behindUntil)) {
      stretch = 128;
    } else if (this.unacked) {
      const rto = Math.min(4_000, Math.max(ENGINE_RTO_MS, 2 * (this.rtt ?? 0) + 100));
      const waited = this.awaitingSince === null ? 0 : real - this.awaitingSince;
      stretch = Math.max(stretch, Math.min(32, Math.max(rto, waited) / ENGINE_RTO_MS));
    }
    const bulkWait = !this.waking && (this.expectingBulk(real) || this.siblingBulk());
    if (this.asked && (weak || bulkWait)) {
      // Older engines time a pending ping from its send even while data
      // arrives. Leave room for a whole 512 KiB flight ahead of the Pong
      // (over a minute at 64 kbit/s). The real silence watchdog still runs.
      const downloading = real - this.bulkAt < CONGESTED_ANSWER_MS;
      stretch = Math.max(stretch, downloading ? 128 : this.waking ? 20 : 12);
    }
    if (this.burst.slow && real - this.bulkAt < 2_000) stretch = Math.max(stretch, 16);
    // Do not stretch a quiet session's next ping behind a past transfer.
    if (this.awaitingSince === null) return Math.min(stretch, 1.5);
    // Half steps, so the rate changes a few times rather than on every tick.
    return Math.ceil(stretch * 2) / 2;
  }

  /** When to tick for an engine deadline. */
  tickAt(deadline: number, real: number): number {
    if (this.upload && deadline > this.upload.ceiling) return real + 250;
    const at = this.clock.realAt(deadline);
    return this.awaitingSince === null ? at : Math.min(at, real + 1_000);
  }

  /**
   * Whether the active relay path owes an answer and has had long enough.
   * `heardAgo` is how long ago its shared socket brought anything at all.
   */
  gaveUp(real: number, heardAgo: number | undefined): boolean {
    this.now(real);
    if (!this.relay || this.awaitingSince === null) return false;
    const waited = real - this.awaitingSince;
    if (!this.expired(real, waited, heardAgo)) return false;
    this.lateAt = Date.now();
    return true;
  }

  private expired(real: number, waited: number, heardAgo: number | undefined): boolean {
    // Inbound traffic cannot hide a completely stuck outbound queue.
    if (this.upload && this.upload.buffered > 0 && real - this.upload.since > CONGESTED_ANSWER_MS) {
      return true;
    }
    if (!this.waking && real < this.behindUntil) return false;
    if (!this.waking && real - this.uploadAt < SLOW_ANSWER_MS) {
      if (waited > LATE_MS) this.lateAt = Date.now();
      return waited > CONGESTED_ANSWER_MS;
    }
    if (!this.waking && this.expectingBulk(real)) {
      // A quick handshake cannot predict transfer time. Only an actual
      // wait earns request slack, and the real silence limit stays bounded.
      if (waited > LATE_MS) this.lateAt = Date.now();
      if (waited <= FIRST_BULK_MS) return false;
    }
    if (!this.waking && this.siblingBulk()) {
      // The first packet may still be in the OS. Only socket progress
      // after the probe can buy a second record, never a fresh deadline.
      const progress = heardAgo !== undefined && heardAgo < waited;
      if (waited <= (progress ? CONGESTED_ANSWER_MS : FIRST_BULK_MS)) return false;
    }
    if (!this.weak) {
      if (this.waking) return waited > 1_500;
      return (
        waited > RELAY_SILENCE_MS - ENGINE_IDLE_PING_MS && real - this.heardAt > RELAY_SILENCE_MS
      );
    }
    if (this.waking) {
      const rtt = this.rtt ?? 0;
      return waited > Math.min(6_000, Math.max(4 * rtt, this.link.wait(4, 3_000, 6_000, 3_000)));
    }
    // One large record can take longer than 10 s. Allow the longer wait
    // during a download and after a stall, including across a path retry.
    const congested =
      (heardAgo !== undefined && heardAgo < waited) ||
      real - this.bulkAt < CONGESTED_ANSWER_MS + SLOW_ANSWER_MS ||
      real - this.stalledAt < TROUBLE_MS;
    if (waited <= (congested ? CONGESTED_ANSWER_MS : SLOW_ANSWER_MS)) return false;
    this.stalledAt = real;
    return true;
  }

  /** How long a packet proves the relay path alive. */
  get freshMs(): number {
    return this.weak ? SLOW_ANSWER_MS : RELAY_SILENCE_MS;
  }

  /** The engine's round trip, measured on its own clock, in real time. */
  realRtt(raw: number, real: number): number {
    if (raw !== this.rawRtt || this.rtt === null) {
      // The engine reports floor((3 * previous + sample) / 4). Only
      // the latest sample experienced the latest clock rate. Converting
      // the entire average would inflate it every time a ping slowed time.
      const sample = this.rawRtt === null ? raw : Math.max(1, 4 * raw - 3 * this.rawRtt);
      const elapsed = this.clock.realSpan(sample, real);
      const estimate = this.rtt === null ? elapsed : (3 * this.rtt + elapsed) / 4;
      this.rawRtt = raw;
      this.rtt = Math.max(1, Math.round(estimate));
      this.link.noteRtt(this.path, this.rtt);
      this.refreshedAt = real;
    }
    return this.rtt;
  }
}
