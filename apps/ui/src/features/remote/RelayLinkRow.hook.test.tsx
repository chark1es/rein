// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RelayLinkStatus } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const { request, listeners } = vi.hoisted(() => ({
  request: vi.fn(),
  listeners: new Set<() => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: (listener: () => void) => {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
}));

import { RELAY_STATUS_POLL_MS, useRelayLinkStatus } from "./RelayLinkRow";

await ensureNamespaces(["settings"]);

const CONNECTED = {
  type: "relay_status",
  status: { state: "connected", attempts: 0 } as RelayLinkStatus,
};

function timeout(): ReinRequestError {
  return new ReinRequestError({
    code: "internal",
    message: "timed out",
    hint: "",
    client: { kind: "requestTimeout" },
  } as never);
}

function unknownRequest(): ReinRequestError {
  return new ReinRequestError({
    code: "invalid_request",
    message: "frame is not valid client JSON",
    hint: "",
  });
}

beforeEach(() => {
  vi.useFakeTimers();
  request.mockReset();
  listeners.clear();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("relay link status hook", () => {
  it("keeps asking after timeouts, backing off, and shows the answer once it comes", async () => {
    request
      .mockRejectedValueOnce(timeout())
      .mockRejectedValueOnce(timeout())
      .mockResolvedValue(CONNECTED);
    const { result } = renderHook(() => useRelayLinkStatus());
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(request).toHaveBeenCalledTimes(1);
    expect(result.current).toBeNull();
    // 5 s after the first failure, 10 s after the second.
    await act(() => vi.advanceTimersByTimeAsync(RELAY_STATUS_POLL_MS));
    expect(request).toHaveBeenCalledTimes(2);
    await act(() => vi.advanceTimersByTimeAsync(RELAY_STATUS_POLL_MS));
    expect(request).toHaveBeenCalledTimes(2);
    await act(() => vi.advanceTimersByTimeAsync(RELAY_STATUS_POLL_MS));
    expect(request).toHaveBeenCalledTimes(3);
    expect(result.current?.state).toBe("connected");
  });

  it("keeps the last answer through a transient failure", async () => {
    request.mockResolvedValueOnce(CONNECTED).mockRejectedValueOnce(timeout());
    const { result } = renderHook(() => useRelayLinkStatus());
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(result.current?.state).toBe("connected");
    await act(() => vi.advanceTimersByTimeAsync(RELAY_STATUS_POLL_MS));
    expect(result.current?.state).toBe("connected");
  });

  it("hides only when the daemon says it does not know the request, until the client changes", async () => {
    request.mockRejectedValueOnce(unknownRequest()).mockResolvedValue(CONNECTED);
    const { result } = renderHook(() => useRelayLinkStatus());
    await act(() => vi.advanceTimersByTimeAsync(0));
    await act(() => vi.advanceTimersByTimeAsync(10 * RELAY_STATUS_POLL_MS));
    expect(request).toHaveBeenCalledTimes(1);
    expect(result.current).toBeNull();

    // Another machine, or a reconnect: ask again.
    await act(async () => {
      for (const listener of listeners) listener();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(request).toHaveBeenCalledTimes(2);
    expect(result.current?.state).toBe("connected");
  });
});
