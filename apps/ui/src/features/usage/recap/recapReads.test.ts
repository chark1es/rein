import { describe, expect, it, vi } from "vitest";

import type { ScopeComputer } from "@/features/settingsScope/scope";
import type { ReinClient } from "@/lib/client/client";

vi.mock("@/lib/store/appStore", () => ({}));
vi.mock("@/lib/client/frames", () => ({}));
vi.mock("@/features/settingsScope/scope", () => ({}));
vi.mock("@/features/remote/remoteStore", () => ({}));
vi.mock("@/features/remote/removedMachines", () => ({}));

const { readEarliestYear, readId, readStatus, uniqueComputers } = await import("./recapReads");

function computer(key: string, over: Partial<ScopeComputer> = {}): ScopeComputer {
  return { key, name: key, seed: key, online: true, front: false, ...over };
}

describe("uniqueComputers", () => {
  it("keeps one way to a computer reached twice, the one that is online", () => {
    const relay = computer("machine:a", { seed: "a", online: false });
    const direct = computer("ssh:a", { seed: "a" });
    const other = computer("machine:b", { seed: "b" });
    expect(uniqueComputers([relay, direct, other])).toEqual([direct, other]);
    expect(uniqueComputers([direct, relay])).toEqual([direct]);
  });
});

describe("readStatus", () => {
  const data = {} as never;

  it("sorts computers by what they add, and keeps one that went offline after it answered", () => {
    const [read, gone, away, broken, slow] = [
      computer("read"),
      computer("gone", { online: false }),
      computer("away", { online: false }),
      computer("broken"),
      computer("slow"),
    ] as const;
    const status = readStatus(
      [read, gone, away, broken, slow],
      {
        [readId("read", 2026)]: { status: "ready", data },
        [readId("gone", 2026)]: { status: "ready", data },
        [readId("away", 2026)]: { status: "reading" },
        [readId("broken", 2026)]: { status: "failed", error: {} as never },
        // Another year's answer says nothing about this one.
        [readId("slow", 2025)]: { status: "ready", data },
      },
      2026,
    );
    expect(status.counted.map((entry) => entry.computer)).toEqual([read, gone]);
    expect(status.offline).toEqual([away]);
    expect(status.failed).toEqual([broken]);
    expect(status.reading).toEqual([slow]);
  });
});

describe("readEarliestYear", () => {
  /** A ledger whose first turn was at `first`. */
  function ledger(first: string): ReinClient {
    return {
      request: async (body: { range: { until: string } }) => ({
        type: "usage_report",
        report: { totals: { turns: Date.parse(first) < Date.parse(body.range.until) ? 1 : 0 } },
      }),
    } as unknown as ReinClient;
  }

  it("finds every year in the picker in at most five requests", async () => {
    for (let year = 2016; year <= 2026; year += 1) {
      const client = ledger(`${year}-01-01T00:00:00Z`);
      const requests = vi.spyOn(client, "request");
      expect(await readEarliestYear(client, 2026)).toBe(year);
      expect(requests.mock.calls.length).toBeLessThanOrEqual(year === 2026 ? 1 : 5);
    }
  });

  it("stops at the year of the first turn, and no further than ten years", async () => {
    expect(await readEarliestYear(ledger("2026-02-01"), 2026)).toBe(2026);
    expect(await readEarliestYear(ledger("2024-12-31T23:59:00Z"), 2026)).toBe(2024);
    expect(await readEarliestYear(ledger("1999-01-01"), 2026)).toBe(2016);
  });
});
