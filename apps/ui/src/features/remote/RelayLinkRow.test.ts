import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { RelayLinkStatus } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: () => () => {},
}));

import { ReinRequestError } from "@/lib/client/errors";
import type { ComputerSignInPhase } from "./computerSignIn";
import { isUnsupported, loadRelayStatus, RelayLinkView } from "./RelayLinkRow";

await ensureNamespaces(["settings"]);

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

  it("words a reason this app does not know instead of showing its key", () => {
    const html = render(
      status({ state: "connecting", last_error: "brand_new_reason" as never, attempts: 1 }),
    );
    expect(html).toContain("The last attempt to reach rein-connect failed.");
    expect(html).not.toContain("hosts.relayLink");
  });

  it("shows a refused upgrade's status code", () => {
    const html = render(status({ state: "connecting", last_error: "refused", http_status: 502 }));
    expect(html).toContain("HTTP 502");
  });

  it("tells a signed-out computer the whole sign-in command", () => {
    const html = render(
      status({ state: "not_signed_in", connect_url: "https://connect.example.com" }),
    );
    expect(html).toContain("Not signed in");
    expect(html).toContain(
      '<span class="q-mono">reind login --connect https://connect.example.com</span>',
    );
  });

  it("falls back to this app's rein-connect, then to saying what to add", () => {
    const fallback = renderToStaticMarkup(
      createElement(RelayLinkView, {
        status: status({ state: "not_signed_in" }),
        now: NOW,
        connectUrl: "https://relay.example.org/",
      }),
    );
    expect(fallback).toContain("reind login --connect https://relay.example.org</span>");
    const none = render(status({ state: "not_signed_in" }));
    expect(none).toContain('<span class="q-mono">reind login --connect</span>');
    expect(none).toContain("rein-connect address");
  });

  it("says Connecting on a first dial and Reconnecting after a failure", () => {
    expect(render(status({ state: "connecting" }))).toContain(">Connecting<");
    expect(render(status({ state: "connecting", last_error: "closed", attempts: 1 }))).toContain(
      "Reconnecting",
    );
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

  it("tells an unknown request from a timeout", () => {
    expect(
      isUnsupported(new ReinRequestError({ code: "invalid_request", message: "x", hint: "" })),
    ).toBe(true);
    expect(
      isUnsupported(
        new ReinRequestError({
          code: "internal",
          message: "timed out",
          hint: "",
          client: { kind: "requestTimeout" },
        } as never),
      ),
    ).toBe(false);
    expect(isUnsupported(new Error("boom"))).toBe(false);
  });

  it("treats an unexpected answer as nothing to show", async () => {
    request.mockResolvedValueOnce({ type: "ack" });
    await expect(loadRelayStatus()).resolves.toBeNull();
  });

  describe("with the desktop's own sign-in (ADR-096)", () => {
    const controls = (phase: ComputerSignInPhase) => ({
      phase,
      onMakeReachable: () => {},
      onSwitch: () => {},
    });
    const withSignIn = (value: RelayLinkStatus, phase: ComputerSignInPhase) =>
      renderToStaticMarkup(
        createElement(RelayLinkView, {
          status: value,
          now: NOW,
          connectUrl: "https://connect.example.com",
          signIn: controls(phase),
        }),
      );

    it("offers to make a signed-out computer reachable, with the command as quieter help", () => {
      const html = withSignIn(status({ state: "not_signed_in" }), { kind: "idle" });
      expect(html).toContain("Your other devices can’t reach this computer yet.");
      expect(html).toContain(">Make this computer reachable</button>");
      expect(html).toContain(
        'Or run <span class="q-mono">reind login --connect https://connect.example.com</span>',
      );
    });

    it("says it is working, then reachable", () => {
      const working = withSignIn(status({ state: "not_signed_in" }), { kind: "working" });
      expect(working).toContain("Making this computer reachable…");
      expect(working).toContain(">Connecting<");
      expect(working).not.toContain("<button");
      const done = withSignIn(status({ state: "connected" }), { kind: "reachable" });
      // Without rein-connect vouching for the computer, no promise about the
      // account's devices: they may still need a code.
      expect(done).toContain("Reachable from your other devices.");
      expect(done).not.toContain("signed in to this account");
      const trusted = renderToStaticMarkup(
        createElement(RelayLinkView, {
          status: status({ state: "connected" }),
          now: NOW,
          signIn: controls({ kind: "reachable" }),
          accountTrusted: true,
        }),
      );
      expect(trusted).toContain("Your devices signed in to this account can reach it.");
      // With a way to open pairing, the next step is a quiet link.
      const withPair = renderToStaticMarkup(
        createElement(RelayLinkView, {
          status: status({ state: "connected" }),
          now: NOW,
          signIn: controls({ kind: "reachable", machineId: "m-desk" }),
          onPair: () => {},
        }),
      );
      expect(withPair).toContain('class="q-link">Pair a phone</button>');
      expect(done).not.toContain("Pair a phone");
    });

    it("names a failure briefly and offers to try again", () => {
      const html = withSignIn(status({ state: "not_signed_in" }), {
        kind: "failed",
        reason: "expired",
      });
      expect(html).toContain("The sign-in expired before it finished.");
      expect(html).toContain(">Make this computer reachable</button>");
      expect(html).toContain("reind login --connect");
    });

    it("says plainly when the computer belongs to another account or relay", () => {
      const account = withSignIn(status({ state: "connected" }), {
        kind: "elsewhere",
        conflict: "different_account",
        connectUrl: "https://connect.example.com",
      });
      expect(account).toContain("This computer is signed in to another account");
      expect(account).toContain(">Use this account</button>");
      const relay = withSignIn(status({ state: "connected" }), {
        kind: "elsewhere",
        conflict: "different_relay",
        connectUrl: "https://other.example.net/",
      });
      expect(relay).toContain("signed in to other.example.net");
      expect(relay).toContain(">Sign this computer in here</button>");
      expect(relay).not.toContain("Use this account");
    });

    it("keeps today's hint for an older daemon or relay", () => {
      const html = withSignIn(status({ state: "not_signed_in" }), { kind: "unsupported" });
      expect(html).toContain("Run <span");
      expect(html).not.toContain("<button");
    });
  });
});
