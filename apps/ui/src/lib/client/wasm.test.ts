import { afterEach, describe, expect, it, vi } from "vitest";

const initWasm = vi.fn<() => Promise<unknown>>();
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({ default: () => initWasm() }));

afterEach(() => {
  initWasm.mockReset();
  vi.resetModules();
});

async function freshLoader() {
  return (await import("./wasm")).loadTransportWasm;
}

describe("loadTransportWasm", () => {
  it("starts the module once and shares it with every caller", async () => {
    initWasm.mockResolvedValue({ ok: true });
    const load = await freshLoader();
    await Promise.all([load(), load(), load()]);
    expect(initWasm).toHaveBeenCalledTimes(1);
  });

  it("asks again after a failed load instead of failing every later connect", async () => {
    initWasm
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValueOnce({ ok: true });
    const load = await freshLoader();
    await expect(load()).rejects.toThrow("Failed to fetch");
    await expect(load()).resolves.toEqual({ ok: true });
    expect(initWasm).toHaveBeenCalledTimes(2);
    // Once it is in, it stays in.
    await load();
    expect(initWasm).toHaveBeenCalledTimes(2);
  });

  it("gives callers waiting on the failed load that failure, not a second fetch", async () => {
    let fail: (error: Error) => void = () => undefined;
    initWasm.mockImplementationOnce(
      () =>
        new Promise((_, reject) => {
          fail = reject;
        }),
    );
    const load = await freshLoader();
    const first = load();
    const second = load();
    fail(new TypeError("offline"));
    await expect(first).rejects.toThrow("offline");
    await expect(second).rejects.toThrow("offline");
    expect(initWasm).toHaveBeenCalledTimes(1);
  });
});
