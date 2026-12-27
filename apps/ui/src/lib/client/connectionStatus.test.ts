import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { APP_RESUMED_EVENT, NETWORK_CHANGED_EVENT } from "./client";
import {
  type ConnectionInput,
  diagnoseConnection,
  problemAction,
  problemDelayMs,
  type RemoteConnectionFacts,
} from "./connectionStatus";
import { clientProto, protoError } from "./errors";
import type { ConnectionSnapshot } from "./types";

function snapshot(next: Partial<ConnectionSnapshot> = {}): ConnectionSnapshot {
  return {
    status: "degraded",
    attempt: 2,
    transport: "encrypted",
    lastConnectedAt: 1,
    lastEventAt: 1,
    latencyMs: null,
    error: null,
    downSince: 1_000,
    nextRetryAt: 5_000,
    lastClose: null,
    ...next,
  };
}

function remote(next: Partial<RemoteConnectionFacts> = {}): RemoteConnectionFacts {
  return {
    viaRelay: true,
    signedIn: true,
    deviceRemoved: false,
    hostOnline: null,
    hostLastSeenAt: null,
    relayReachable: null,
    approvalPending: false,
    ...next,
  };
}

function diagnose(input: Partial<ConnectionInput>) {
  return diagnoseConnection({
    snapshot: snapshot(),
    deviceOnline: true,
    remote: null,
    ...input,
  });
}

describe("connection status model (ADR-092)", () => {
  it("is quiet while online and during a first connect that has not failed", () => {
    expect(diagnose({ snapshot: snapshot({ status: "online" }) })).toBeNull();
    expect(
      diagnose({ snapshot: snapshot({ status: "connecting", attempt: 0, downSince: null }) }),
    ).toBeNull();
  });

  it("puts this device's missing network first, on the device hop", () => {
    const problem = diagnose({
      deviceOnline: false,
      remote: remote({ hostOnline: false, relayReachable: false }),
      snapshot: snapshot({ status: "connecting", attempt: 0 }),
    });
    expect(problem).toMatchObject({ reason: "network", severity: "transient", hop: "device" });
    expect(problem?.hops).toEqual([
      { hop: "device", result: "failed" },
      { hop: "relay", result: "unchecked" },
      { hop: "host", result: "unchecked" },
    ]);
    expect(problem && problemAction(problem)).toBeNull();
    expect(problem && problemDelayMs(problem)).toBe(0);
  });

  it("names a computer rein-connect says is offline, with since when", () => {
    const problem = diagnose({ remote: remote({ hostOnline: false, hostLastSeenAt: 42 }) });
    expect(problem).toMatchObject({ reason: "host_offline", hop: "host", offlineSince: 42 });
    // rein-connect answered presence, so the relay hop is known good.
    expect(problem?.hops.map((hop) => hop.result)).toEqual(["ok", "ok", "failed"]);
    expect(problem && problemAction(problem)).toBe("retry");
  });

  it("blames rein-connect when it did not answer and the computer is not known online", () => {
    expect(diagnose({ remote: remote({ relayReachable: false }) })).toMatchObject({
      reason: "relay_unavailable",
      hop: "relay",
    });
    expect(
      diagnose({
        remote: remote(),
        snapshot: snapshot({ error: clientProto("internal", "relayError") }),
      }),
    ).toMatchObject({ reason: "relay_unavailable" });
    // Online by presence and rein-connect answering: the relay works, the
    // path to the computer does not.
    expect(
      diagnose({
        remote: remote({ relayReachable: true, hostOnline: true }),
        snapshot: snapshot({ error: clientProto("internal", "noAnswer") }),
      }),
    ).toMatchObject({ reason: "host_unreachable", hop: "host" });
  });

  it("lets current route failures beat cached presence, and marks stale hops unchecked", () => {
    // The last machine read failed: its "offline" is from before the outage.
    const stale = diagnose({ remote: remote({ hostOnline: false, relayReachable: false }) });
    expect(stale).toMatchObject({ reason: "relay_unavailable", hop: "relay", offlineSince: null });
    expect(stale?.hops).toEqual([
      { hop: "device", result: "ok" },
      { hop: "relay", result: "failed" },
      { hop: "host", result: "unchecked" },
    ]);
    // The transport reports the relay unreachable now; cached "online" or
    // "offline" does not move the blame to the computer.
    const typedNow = snapshot({
      error: {
        ...clientProto("internal", "noAnswer"),
        client: { kind: "relayUnreachable", params: { reason: "network" } },
      } as ConnectionSnapshot["error"],
    });
    for (const hostOnline of [true, false]) {
      expect(
        diagnose({ remote: remote({ hostOnline, relayReachable: true }), snapshot: typedNow }),
      ).toMatchObject({ reason: "relay_unavailable" });
    }
  });

  it("reads the transport's typed relay failures (ADR-091)", () => {
    const typed = (kind: string, reason: string) =>
      snapshot({
        error: {
          ...clientProto("internal", "noAnswer"),
          client: { kind, params: { reason } },
        } as ConnectionSnapshot["error"],
      });
    expect(
      diagnose({ remote: remote(), snapshot: typed("relaySignedOut", "signed_out") }),
    ).toMatchObject({
      reason: "signed_out",
      severity: "blocked",
    });
    expect(
      diagnose({ remote: remote(), snapshot: typed("relayHostOffline", "host_offline") }),
    ).toMatchObject({
      reason: "host_offline",
    });
    expect(
      diagnose({ remote: remote(), snapshot: typed("relayUnreachable", "network") }),
    ).toMatchObject({
      reason: "relay_unavailable",
    });
  });

  it("treats a relay restart (1012) as transient and quiet", () => {
    const problem = diagnose({
      remote: remote(),
      snapshot: snapshot({ lastClose: { code: 1012, reason: "relay_restarting" } }),
    });
    expect(problem).toMatchObject({ reason: "relay_restarting", severity: "transient" });
    expect(problem && problemDelayMs(problem)).toBe(4_000);
    expect(
      diagnose({ snapshot: snapshot({ error: protoError("internal", "relay_restarting") }) }),
    ).toMatchObject({ reason: "relay_restarting" });
  });

  it("reads a relay restart from the transport's close kind or its degraded detail", () => {
    expect(
      diagnose({
        remote: remote(),
        snapshot: snapshot({ error: clientProto("internal", "relayRestarting") }),
      }),
    ).toMatchObject({ reason: "relay_restarting", hop: "relay", severity: "transient" });
    expect(
      diagnose({ remote: remote(), snapshot: snapshot({ transportDetail: "relay_restarting" }) }),
    ).toMatchObject({ reason: "relay_restarting" });
  });

  it("counts a transport's restart detail only while it is degraded", () => {
    expect(
      diagnose({
        remote: remote(),
        snapshot: snapshot({ status: "offline", transportDetail: "relay_restarting" }),
      }),
    ).not.toMatchObject({ reason: "relay_restarting" });
  });

  it("needs the person for sign-in, refused credentials, a switched-off host and old versions", () => {
    expect(diagnose({ remote: remote({ signedIn: false }) })).toMatchObject({
      reason: "signed_out",
      severity: "blocked",
      hop: "relay",
    });
    expect(diagnose({ remote: remote({ deviceRemoved: true }) })).toMatchObject({
      reason: "signed_out",
    });
    const refused = diagnose({
      snapshot: snapshot({ status: "offline", error: clientProto("unauthorized", "unauthorized") }),
    });
    expect(refused).toMatchObject({ reason: "auth_expired", severity: "blocked", hop: "host" });
    expect(refused && problemAction(refused)).toBe("settings");
    expect(
      diagnose({ snapshot: snapshot({ error: clientProto("internal", "relayHostDisabled") }) }),
    ).toMatchObject({ reason: "host_disabled", severity: "blocked" });
    expect(
      diagnose({
        snapshot: snapshot({ status: "offline", lastClose: { code: 4402, reason: "" } }),
      }),
    ).toMatchObject({ reason: "unsupported_version", severity: "blocked" });
    expect(
      diagnose({ snapshot: snapshot({ error: protoError("unsupported", "protocol 2 only") }) }),
    ).toMatchObject({ reason: "unsupported_version" });
  });

  it("waits for a host that has not let this device in yet", () => {
    const problem = diagnose({
      remote: remote({ approvalPending: true }),
      snapshot: snapshot({ status: "connecting", attempt: 0, downSince: null }),
    });
    expect(problem).toMatchObject({ reason: "approval_pending", severity: "transient" });
    expect(problem && problemDelayMs(problem)).toBe(0);
  });

  it("falls back to an unreachable computer on a direct route", () => {
    const problem = diagnose({
      snapshot: snapshot({ error: clientProto("internal", "noAnswer") }),
    });
    expect(problem).toMatchObject({ reason: "host_unreachable", route: "direct" });
    expect(problem?.hops).toEqual([
      { hop: "device", result: "ok" },
      { hop: "host", result: "failed" },
    ]);
    expect(problem && problemDelayMs(problem)).toBe(1_000);
    // A client that stopped retrying shows at once.
    const stopped = diagnose({ snapshot: snapshot({ status: "offline" }) });
    expect(stopped?.retrying).toBe(false);
    expect(stopped && problemDelayMs(stopped)).toBe(0);
  });

  it("matches the resume and network events from both mobile shells", () => {
    const shell = readFileSync(
      new URL("../../../../mobile/src-tauri/src/lib.rs", import.meta.url),
      "utf8",
    );
    expect(shell).toContain(`new CustomEvent('${APP_RESUMED_EVENT}'`);
    // The Android activity's network wake (ADR-221).
    const activity = readFileSync(
      new URL(
        "../../../../mobile/native/android/app/src/main/java/dev/spwnd/rein/MainActivity.kt",
        import.meta.url,
      ),
      "utf8",
    );
    expect(activity).toContain(`new Event('${NETWORK_CHANGED_EVENT}')`);
    const life = readFileSync(
      new URL("../../../../mobile/native/ios/Sources/ReinPush/ReinAppLife.swift", import.meta.url),
      "utf8",
    );
    expect(life).toContain(`new Event('${NETWORK_CHANGED_EVENT}')`);
  });
});
