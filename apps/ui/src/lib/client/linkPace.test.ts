import { describe, expect, it, vi } from "vitest";

import { LinkQuality, RelayPace } from "./linkPace";

/** What the engine reports with a ping in flight since its idle limit. */
const asked = { deadline: 4_001, buffered: 0, dialing: false };

describe("pacing the engine on a relay path (ADR-293)", () => {
  it("keeps exact real time on a direct path, whatever the relay was like", () => {
    const link = new LinkQuality();
    link.noteTrouble();
    const pace = new RelayPace(link);
    pace.activate(false, 10.3);
    pace.sent();
    pace.settle(20.7, { deadline: 270, buffered: 0, dialing: false });
    expect(pace.now(60_000.9)).toBe(60_000.9);
    expect(pace.tickAt(61_000, 60_000.9)).toBe(61_000);
    expect(pace.gaveUp(120_000, undefined)).toBe(false);
  });

  it("holds a retransmit until the link's own round trip has passed", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    expect(pace.realRtt(1_000, 1_000)).toBe(1_000);
    pace.sent();
    pace.settle(1_000, { deadline: 1_250, buffered: 0, dialing: false });
    expect(pace.now(3_000)).toBeLessThan(1_250);
    expect(pace.now(3_400)).toBeGreaterThan(1_250);
  });

  it("keeps a steady round trip when the engine slows down during a ping", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    expect(pace.realRtt(960, 960)).toBe(960);
    pace.settle(1_400, asked);
    // The next 960 ms ping took 80 engine ms. The engine reports its
    // weighted average of 960 and 80.
    expect(pace.realRtt(740, 2_360)).toBe(960);
  });

  it("allows the first full record on a narrow link with no speed hint", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.realRtt(50, 50);
    const finishRead = pace.expectBulk();
    pace.settle(1_400, asked);
    for (let t = 2_000; t <= 10_000; t += 1_000) {
      expect(pace.gaveUp(t, undefined)).toBe(false);
      pace.settle(t, asked);
    }
    expect(pace.now(10_000)).toBeLessThan(4_001);
    pace.heard(10_000, 65_536);
    finishRead(false);
    expect(pace.weak).toBe(true);
  });

  it("releases the grace after a quick reply and preserves the wake deadline", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.expectBulk()(false);
    pace.settle(1_400, asked);
    expect(pace.gaveUp(4_100, undefined)).toBe(true);

    const waking = new RelayPace(new LinkQuality());
    waking.activate(true, 0);
    waking.expectBulk();
    waking.woke(100);
    expect(waking.gaveUp(1_601, undefined)).toBe(true);
  });

  it("gives up a silent path after 4 s on a good link and later on a poor one", () => {
    const good = new RelayPace(new LinkQuality());
    good.activate(true, 0);
    good.settle(1_400, asked);
    expect(good.gaveUp(4_000, undefined)).toBe(false);
    expect(good.gaveUp(4_100, undefined)).toBe(true);

    const link = new LinkQuality();
    link.noteTrouble();
    const poor = new RelayPace(link);
    poor.activate(true, 0);
    poor.settle(1_400, asked);
    for (const at of [4_100, 8_000, 11_300]) expect(poor.gaveUp(at, undefined)).toBe(false);
    // The engine's own 4 s must not run out first.
    expect(poor.now(11_300)).toBeLessThan(4_000);
    expect(poor.gaveUp(11_500, undefined)).toBe(true);
  });

  it("sends an idle ping on time and waits only for bytes already ahead of it", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.settle(0, { ...asked, deadline: 1_333, buffered: 50_000 });
    expect(pace.tickAt(1_333, 0)).toBe(1_333);
    pace.settle(1_400, { ...asked, buffered: 40_000 });
    pace.settle(3_900, { ...asked, buffered: 20_000 });
    expect(pace.gaveUp(4_100, 0)).toBe(false);
    for (let at = 5_000; at <= 11_000; at += 1_000) {
      pace.settle(at, { ...asked, buffered: 128 * 1024 });
      expect(pace.gaveUp(at, 0)).toBe(false);
      expect(pace.now(at)).toBeLessThan(asked.deadline);
    }
    expect(pace.gaveUp(11_200, 0)).toBe(true);
  });

  it("keeps the engine alive through the bounded shared relay grace", () => {
    const link = new LinkQuality();
    link.noteTrouble();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.settle(1_400, { ...asked, deadline: 1_500 });
    for (let at = 2_400; at <= 26_400; at += 1_000) {
      expect(pace.gaveUp(at, 50)).toBe(false);
      expect(pace.now(at)).toBeLessThan(4_000);
    }
    expect(pace.gaveUp(26_401, 50)).toBe(true);
  });

  it("waits for a sibling's two large records ahead of a pong at 64 kbit/s", () => {
    const link = new LinkQuality();
    link.noteTrouble();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.settle(1_400, asked);
    // The other channel receives complete records. They count as socket
    // progress but must never refresh this machine's own receive time.
    for (let at = 2_400; at <= 18_400; at += 1_000) {
      const heardAgo = at < 8_192 ? at : at % 8_192;
      expect(pace.gaveUp(at, heardAgo)).toBe(false);
      expect(pace.now(at)).toBeLessThan(asked.deadline);
    }
    pace.heard(18_500, 80);
    expect(pace.gaveUp(18_501, 1)).toBe(false);
  });

  it.each([true, false])(
    "holds a 256 KiB upload at 128 kbit/s, browser queue visible = %s",
    (visible) => {
      const link = new LinkQuality();
      link.noteTrouble();
      const pace = new RelayPace(link);
      pace.activate(true, 0);
      pace.sent(256 * 1024);
      for (let at = 0; at <= 16_000; at += 250) {
        const buffered = visible ? 256 * 1024 - 16 * at : 0;
        pace.settle(at, { ...asked, deadline: 250, buffered });
        expect(pace.now(at)).toBeLessThan(250);
        expect(pace.gaveUp(at, undefined)).toBe(false);
      }
      pace.heard(16_500, 90);
      pace.settle(16_500, { ...asked, deadline: pace.now(16_500) + 1_333 });
      expect(pace.now(17_500)).toBeGreaterThan(250);
    },
  );

  it("protects the first attachment on a low-latency but narrow uplink", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.realRtt(50, 50);
    const start = pace.now(50);
    expect(pace.weak).toBe(false);
    pace.sent(24 * 1024 + 16);
    for (let at = 50; at < 3_250; at += 250) {
      pace.settle(at, { ...asked, deadline: start + 250 });
      expect(pace.gaveUp(at, undefined)).toBe(false);
      expect(pace.now(at)).toBeLessThan(start + 250);
    }
  });

  it("paces a replay flushed before relay activation with zero socket buffering", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(false, 0);
    for (let i = 0; i < 16; i++) pace.sent(32 * 1024 + 16);
    pace.activate(true, 50);
    // The engine replays one framed chunk per acknowledgement. There
    // is no new application send, and the OS accepts every byte at once.
    for (let i = 0; i < 16; i++) {
      const start = 50 + i * 5_000;
      const deadline = pace.now(start) + 250;
      pace.settle(start, { ...asked, deadline, written: 32 * 1024 + 96 });
      for (let at = start + 250; at <= start + 5_000; at += 250) {
        pace.settle(at, { ...asked, deadline });
        expect(pace.gaveUp(at, undefined)).toBe(false);
        expect(pace.now(at)).toBeLessThan(deadline);
      }
      pace.heard(start + 5_000, 96);
      pace.settle(start + 5_000, { ...asked, deadline: pace.now(start + 5_000) + 1_333 });
    }
  });

  it("holds an OS-buffered upload through live events at 64 kbit/s plus the RTT", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.realRtt(1_500, 1_500);
    const start = pace.now(1_500);
    pace.sent(32 * 1024 + 16);
    const retry = start + 250;
    pace.settle(1_500, { ...asked, deadline: retry });
    // The OS accepted everything. Events keep giving bare ACKs a chance
    // to run the engine clock at full speed during transmission.
    for (let at = 1_600; at <= 7_100; at += 100) {
      pace.heard(at, 500);
      const ack = Math.min(retry, Math.floor(pace.now(at)) + 40);
      pace.settle(at, { ...asked, deadline: ack });
      expect(pace.now(at + 40)).toBeLessThan(retry);
      pace.settle(at + 40, { ...asked, deadline: retry });
    }
    pace.heard(7_200, 80);
    pace.settle(7_200, { ...asked, deadline: pace.now(7_200) + 1_333 });
    expect(pace.now(8_200)).toBeGreaterThan(retry);
  });

  it("bounds a stuck upload even if the daemon keeps sending", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.sent();
    for (let at = 0; at <= 25_000; at += 500) {
      pace.heard(at, 100);
      pace.settle(at, { ...asked, deadline: 250, buffered: 128 * 1024 });
      expect(pace.now(at)).toBeLessThan(250);
      expect(pace.gaveUp(at, 0)).toBe(false);
    }
    expect(pace.gaveUp(25_001, 0)).toBe(true);
  });

  it("allows an acknowledgement promptly during a paced upload", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.sent();
    pace.heard(100, 10_000);
    pace.settle(100, { ...asked, deadline: 140, buffered: 10_000 });
    expect(pace.tickAt(140, 100)).toBe(140);
    pace.settle(140, { ...asked, deadline: 250, buffered: 10_000 });
    expect(pace.now(240)).toBeLessThan(150);
  });

  it("keeps a stable high RTT current while authenticated traffic arrives", () => {
    vi.useFakeTimers();
    try {
      const link = new LinkQuality();
      const pace = new RelayPace(link);
      pace.activate(true, 0);
      pace.realRtt(900, 900);
      vi.advanceTimersByTime(90_000);
      pace.heard(90_900, 80);
      vi.advanceTimersByTime(40_000);
      expect(link.weak).toBe(true);
      vi.advanceTimersByTime(90_000);
      expect(link.weak).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a delayed pong alive through a complete 64 kbit/s relay window", () => {
    const link = new LinkQuality();
    link.noteTrouble();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.settle(1_333, asked);
    // Each full record takes 8.192 s. Older engines keep the ping's
    // absolute deadline even as the last authenticated packet advances.
    const pending = { ...asked, deadline: 5_334 };
    let at = 1_333;
    for (let record = 0; record < 8; record++) {
      for (let i = 0; i < 8; i++) {
        at += 1_024;
        expect(pace.gaveUp(at, undefined)).toBe(false);
        expect(pace.now(at)).toBeLessThan(pending.deadline);
      }
      pace.heard(at, 65_536);
      const ack = Math.floor(pace.now(at)) + 40;
      pace.settle(at, { ...asked, deadline: ack });
      at += 40;
      pace.settle(at, pending);
    }
    // The last acknowledgement used 40 ms of the silence budget.
    at -= 40;
    for (let i = 0; i < 25; i++) {
      at += 1_000;
      expect(pace.gaveUp(at, undefined)).toBe(false);
      expect(pace.now(at)).toBeLessThan(pending.deadline);
    }
    expect(pace.gaveUp(at + 1, undefined)).toBe(true);
  });

  it("allows a slow download to finish its next record without waiting forever", () => {
    const link = new LinkQuality();
    link.noteTrouble();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.heard(100, 60_000);
    pace.settle(1_500, { ...asked, deadline: 4_101 });
    for (let at = 2_500; at <= 26_500; at += 1_000) {
      expect(pace.gaveUp(at, undefined)).toBe(false);
    }
    expect(pace.gaveUp(26_501, undefined)).toBe(true);
  });

  it("does not count the time this device slept", () => {
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.settle(1_400, asked);
    expect(pace.gaveUp(60_000, undefined)).toBe(false);
  });

  it("keeps a slow machine's estimate separate from its faster sibling", () => {
    const link = new LinkQuality();
    const fast = new RelayPace(link);
    const slow = new RelayPace(link);
    fast.activate(true, 0);
    slow.activate(true, 0);
    fast.realRtt(50, 50);
    slow.realRtt(900, 900);
    expect(slow.weak).toBe(true);
    expect(fast.weak).toBe(false);
    expect(link.weak).toBe(false);
    fast.activate(false, 1_000);
    expect(link.weak).toBe(true);
  });

  it.each([50, 4_100])("keeps a machine timeout local before a relay check (%i ms)", (age) => {
    const link = new LinkQuality();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.settle(1_400, asked);
    expect(pace.gaveUp(4_100, age)).toBe(true);
    expect(pace.weak).toBe(true);
    expect(link.weak).toBe(false);
  });

  it("learns that a path is poor from one late answer", () => {
    const link = new LinkQuality();
    const pace = new RelayPace(link);
    pace.activate(true, 0);
    pace.settle(1_400, asked);
    expect(link.weak).toBe(false);
    pace.heard(4_000, 300);
    expect(pace.weak).toBe(true);
    expect(link.weak).toBe(false);
  });
});
