// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  visitThread: vi.fn(),
}));

import type { ConnectionStatus } from "@/lib/client/types";
import { getState, store, visitThread } from "@/lib/store/appStore";
import { VisitWhileViewed } from "./VisitWhileViewed";

const link = (status: ConnectionStatus) =>
  act(() => {
    const state = getState();
    store.setState({ ...state, connection: { ...state.connection, status } });
  });

describe("a thread read while its computer is out of reach (ADR-297)", () => {
  beforeEach(() => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    vi.mocked(visitThread).mockClear();
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("is recorded once, after the reconnect", () => {
    link("degraded");
    const { rerender } = render(<VisitWhileViewed threadId="t_1" unread />);
    // The request would only fail, and nothing asked again after it.
    expect(visitThread).not.toHaveBeenCalled();

    link("online");
    expect(vi.mocked(visitThread).mock.calls).toEqual([["t_1"]]);

    // The daemon's answer cleared it: another drop records nothing.
    rerender(<VisitWhileViewed threadId="t_1" unread={false} />);
    link("degraded");
    link("online");
    expect(visitThread).toHaveBeenCalledTimes(1);
  });
});
