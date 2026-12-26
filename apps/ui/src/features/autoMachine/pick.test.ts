import { describe, expect, it } from "vitest";
import type { MachineCapacity } from "@/gen";
import { type Candidate, freeCores, pickMachine, roomOf } from "./pick";

const GIB = 1024 ** 3;

function capacity(memoryGib: number, freeOf8: number): MachineCapacity {
  return {
    age_ms: 0,
    memory: "none",
    disk: "none",
    cpu: "none",
    memory_available_bytes: memoryGib * GIB,
    memory_total_bytes: 64 * GIB,
    cpu_cores: 8,
    cpu_idle: freeOf8 / 8,
  };
}

function candidate(machine: string, extra: Partial<Candidate> = {}): Candidate {
  return { machine, capacity: null, warning: "none", preferred: false, ...extra };
}

describe("pickMachine", () => {
  it("takes the computer with the most of whichever is scarcer", () => {
    // Plenty of memory does not make up for busy CPUs.
    expect(
      pickMachine([
        candidate("busy", { capacity: capacity(48, 0.5) }),
        candidate("even", { capacity: capacity(16, 6) }),
      ]),
    ).toBe("even");
    expect(
      pickMachine([
        candidate("full", { capacity: capacity(1, 8) }),
        candidate("even", { capacity: capacity(16, 6) }),
      ]),
    ).toBe("even");
  });

  it("keeps the usual computer when the difference is small", () => {
    const close = [
      candidate("usual", { capacity: capacity(15, 6) }),
      candidate("other", { capacity: capacity(16, 6.5) }),
    ];
    expect(pickMachine(close)).toBe("usual");
    expect(pickMachine([...close].reverse())).toBe("other");
  });

  it("prefers a chosen computer only while it has room", () => {
    const roomy = candidate("roomy", { capacity: capacity(48, 8) });
    const small = { capacity: capacity(6, 3), preferred: true };
    expect(pickMachine([roomy, candidate("small", small)])).toBe("small");
    for (const warning of ["elevated", "severe"] as const) {
      expect(pickMachine([roomy, candidate("small", { ...small, warning })])).toBe("roomy");
    }
  });

  it("puts an unknown computer after a healthy one and before one nearly out", () => {
    const unknown = candidate("unknown");
    const healthy = candidate("healthy", { capacity: capacity(8, 4) });
    const out = candidate("out", { capacity: capacity(48, 8), warning: "severe" });
    expect(pickMachine([unknown, healthy])).toBe("healthy");
    expect(pickMachine([out, unknown])).toBe("unknown");
    // Known by nobody: the usual order.
    expect(pickMachine([unknown, candidate("second")])).toBe("unknown");
    expect(pickMachine([])).toBeNull();
  });
});

describe("room", () => {
  it("reads the busier of the load average and the idle time", () => {
    const base = capacity(8, 8);
    expect(freeCores({ ...base, cpu_load_per_core: 0.75 })).toBe(2);
    expect(freeCores({ ...base, cpu_load_per_core: 4 })).toBe(0);
  });

  it("treats a figure the system does not give as middling, never as free", () => {
    const { memory_available_bytes: _memory, ...mac } = capacity(8, 8);
    expect(roomOf(mac)).toBe(0.5);
    const { cpu_cores: _cores, ...windows } = capacity(48, 8);
    expect(freeCores(windows)).toBeNull();
    expect(roomOf(windows)).toBe(0.5);
  });
});
