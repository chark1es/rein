import { describe, expect, it } from "vitest";

import { sshRowStatus } from "./SshComputersSection";

describe("an SSH computer's row in Settings → Hosts (ADR-142)", () => {
  it("is connected only when the tunnel is up and the app's connection is online", () => {
    expect(sshRowStatus("up", "online")).toEqual({ tone: "on", kind: "connected" });
    expect(sshRowStatus("up", "connecting")).toEqual({ tone: "wait", kind: "connecting" });
    expect(sshRowStatus("connecting", "online")).toEqual({ tone: "wait", kind: "connecting" });
  });

  it("says why the tunnel dropped and when it dials again", () => {
    expect(
      sshRowStatus({ waiting: { retry_in_ms: 4_400, reason: "unreachable" } }, "offline"),
    ).toEqual({ tone: "off", kind: "retrying", seconds: 4, reason: "unreachable" });
    expect(
      sshRowStatus({ waiting: { retry_in_ms: 10, reason: "auth_needed" } }, undefined),
    ).toMatchObject({ seconds: 1 });
    expect(sshRowStatus("stopped", "online")).toEqual({ tone: "off", kind: "stopped" });
  });
});

describe("a computer that refused this app (ADR-142)", () => {
  it("is refused, not connecting, when the connection stopped on a refusal over a healthy tunnel", () => {
    expect(sshRowStatus("up", "offline", "unauthorized")).toEqual({ tone: "off", kind: "refused" });
    expect(sshRowStatus("up", "offline", "forbidden")).toEqual({ tone: "off", kind: "refused" });
    // A dropped link still reconnects by itself.
    expect(sshRowStatus("up", "offline", "internal")).toEqual({ tone: "wait", kind: "connecting" });
    expect(sshRowStatus("up", "offline", null)).toEqual({ tone: "wait", kind: "connecting" });
  });
});
