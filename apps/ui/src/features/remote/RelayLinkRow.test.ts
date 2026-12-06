import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { RelayLinkStatus } from "@/gen";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
}));

import { loadRelayStatus, RelayLinkView } from "./RelayLinkRow";

const NOW = Date.parse("2026-12-06T14:30:00Z");

function render(status: RelayLinkStatus): string {
  return renderToStaticMarkup(createElement(RelayLinkView, { status, now: NOW }));
}

function status(partial: Partial<RelayLinkStatus> & Pick<RelayLinkStatus, "state">) {
  return { attempts: 0, ...partial } as RelayLinkStatus;
}

beforeEach(() => {
  request.mockReset();
});

describe("relay link row", () => {
  it("says since when the link is up", () => {
    const html = render(status({ state: "connected", connected_since: "2026-12-06T14:02:00Z" }));
    expect(html).toContain("rein-connect");
    expect(html).toContain("Connected since");
    expect(html).toContain('class="q-dot on"');
  });

  it("names the reason and the next try while reconnecting", () => {
    const html = render(
      status({
        state: "connecting",
        last_error: "silent",
        next_retry_at: "2026-12-06T14:30:20Z",
        attempts: 2,
      }),
    );
    expect(html).toContain("Reconnecting");
    expect(html).toContain("The connection went quiet, so it was dropped.");
    expect(html).toContain("Next try at");
  });

  it("shows a refused upgrade's status code", () => {
    const html = render(status({ state: "connecting", last_error: "refused", http_status: 502 }));
    expect(html).toContain("HTTP 502");
  });

  it("tells a signed-out computer how to sign in", () => {
    const html = render(status({ state: "not_signed_in" }));
    expect(html).toContain("Not signed in");
    expect(html).toContain('<span class="q-mono">reind login</span>');
  });

  it("marks a refused session as needing the person", () => {
    const html = render(status({ state: "signed_out" }));
    expect(html).toContain("Signed out");
    expect(html).toContain("q-danger");
  });

  it("shows nothing for a daemon without the relay", () => {
    expect(render(status({ state: "off" }))).toBe("");
  });

  it("asks the daemon with a short deadline", async () => {
    request.mockResolvedValueOnce({
      type: "relay_status",
      status: status({ state: "connected" }),
    });
    await expect(loadRelayStatus()).resolves.toMatchObject({ state: "connected" });
    expect(request).toHaveBeenCalledWith({ type: "get_relay_status" }, { timeoutMs: 5_000 });
  });

  it("treats an unexpected answer as nothing to show", async () => {
    request.mockResolvedValueOnce({ type: "ack" });
    await expect(loadRelayStatus()).resolves.toBeNull();
  });
});
