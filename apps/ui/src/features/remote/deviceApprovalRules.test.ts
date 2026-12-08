import { describe, expect, it } from "vitest";

import type { ConnectDevice, DeviceApproval } from "@/gen";
import { approveFailure, cleanCode, codeFromSearch, secondsLeft } from "./approveComputer";
import { newDevices, othersWaiting, ownWait, timeLeft } from "./deviceApprovalRules";

function device(id: string, createdAt: string, extra: Partial<ConnectDevice> = {}): ConnectDevice {
  return {
    id,
    kind: "mobile",
    name: id,
    machine_id: null,
    proof_public_key: "k",
    noise_static_public_key: null,
    platform: "android",
    created_at: createdAt,
    last_seen: null,
    revoked_at: null,
    scopes: [],
    ...extra,
  } as ConnectDevice;
}

const T0 = Date.parse("2026-12-08T10:00:00Z");

describe("new devices on the account (ADR-121)", () => {
  it("shows devices that signed in after this app last looked, never itself", () => {
    const devices = [
      device("old", "2026-12-08T09:00:00Z"),
      device("new", "2026-12-08T10:05:00Z"),
      device("self", "2026-12-08T10:06:00Z"),
      device("gone", "2026-12-08T10:07:00Z", { revoked_at: "2026-12-08T10:08:00Z" }),
    ];
    expect(newDevices(devices, [], "self", T0).map((entry) => entry.id)).toEqual(["new"]);
  });

  it("alerts nothing the first time this app sees the account", () => {
    expect(newDevices([device("new", "2026-12-08T10:05:00Z")], [], null, null)).toEqual([]);
  });

  it("leaves a waiting device to its own row", () => {
    const waiting: DeviceApproval[] = [
      { device_id: "new", code: "042917", expires_at: "2026-12-08T10:15:00Z" },
    ];
    expect(newDevices([device("new", "2026-12-08T10:05:00Z")], waiting, "self", T0)).toEqual([]);
    expect(othersWaiting(waiting, "self", T0).map((entry) => entry.code)).toEqual(["042917"]);
    expect(othersWaiting(waiting, "new", T0)).toEqual([]);
    expect(ownWait(waiting, "new")?.code).toBe("042917");
    expect(othersWaiting(waiting, "self", Date.parse("2026-12-08T10:16:00Z"))).toEqual([]);
  });

  it("counts down in minutes and seconds", () => {
    expect(timeLeft("2026-12-08T10:09:05Z", T0)).toBe("9:05");
    expect(timeLeft("2026-12-08T09:00:00Z", T0)).toBe("0:00");
  });
});

describe("approving a computer by its code (ADR-121)", () => {
  it("reads the code from the link and keeps only what a code holds", () => {
    expect(codeFromSearch("?code=g795-s6kt")).toBe("G795-S6KT");
    expect(codeFromSearch("?code=AB%26x%3D1")).toBe("ABX1");
    expect(codeFromSearch("")).toBe("");
    expect(cleanCode("a".repeat(40))).toHaveLength(32);
  });

  it("names each refusal", () => {
    expect(approveFailure({ code: "grant_not_found" })).toBe("notFound");
    expect(approveFailure({ code: "grant_code_mismatch" })).toBe("notFound");
    expect(approveFailure({ code: "grant_expired" })).toBe("expired");
    expect(approveFailure({ code: "grant_already_approved" })).toBe("alreadyApproved");
    expect(approveFailure({ code: "app_required" })).toBe("notApp");
    expect(approveFailure({ code: "rate_limited" })).toBe("rateLimited");
    expect(approveFailure(new Error("offline"))).toBe("other");
  });

  it("counts the seconds a request has left", () => {
    const grant = {
      grant_id: "g",
      machine_name: "box",
      platform: "linux",
      user_code: "G795-S6KT",
      expires_at: "2026-12-08T10:02:00Z",
    };
    expect(secondsLeft(grant, T0)).toBe(120);
    expect(secondsLeft(grant, Date.parse("2026-12-08T11:00:00Z"))).toBe(0);
  });
});
