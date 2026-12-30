// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  setSecret: vi.fn(async () => {}),
  restartOnOwnWayIn: vi.fn(),
  forgetSavedTarget: vi.fn(async () => {}),
  endpoint: "192.168.1.24:47800",
}));

vi.mock("@/lib/client/secure", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/client/secure")>();
  return {
    ...actual,
    // The wasm decoder, minus the wasm: the endpoint is read as the
    // transport would dial it.
    decodeDirectPairing: vi.fn(async () => ({
      endpoint: calls.endpoint,
      daemonPublic: "d",
      psk: "p",
      label: null,
      url: actual.directEndpointUrl(calls.endpoint),
    })),
    pinnedDaemonKey: () => "pinned-key",
  };
});
vi.mock("@/lib/platform/secrets", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/secrets")>()),
  setSecret: calls.setSecret,
}));
vi.mock("./remoteStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./remoteStore")>()),
  restartOnOwnWayIn: calls.restartOnOwnWayIn,
}));
vi.mock("@/lib/store/cache/instance", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/cache/instance")>()),
  forgetSavedTarget: calls.forgetSavedTarget,
}));

import { i18n } from "@/lib/i18n";
import { endRefusals, refusalOf } from "@/lib/store/refusals";
import { adoptDirectPairing } from "./addComputer";

const DIRECT = "rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=abcd&p=one-time";

function servedFrom(origin: string) {
  const url = new URL(origin);
  vi.spyOn(window, "location", "get").mockReturnValue({
    ...window.location,
    origin: url.origin,
    protocol: url.protocol,
  } as Location);
}

beforeEach(() => {
  calls.endpoint = "192.168.1.24:47800";
  calls.setSecret.mockClear();
  calls.restartOnOwnWayIn.mockClear();
  calls.forgetSavedTarget.mockClear();
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

describe("a direct pairing link in the hosted web app (ADR-098)", () => {
  it("is refused for any plain socket, loopback included, before anything is stored or replaced", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    for (const origin of ["https://relay.example", "http://relay.example"]) {
      servedFrom(origin);
      for (const endpoint of [
        "192.168.1.24:47800",
        "ws://atlas.tail1234.ts.net:47800",
        "http://100.64.0.7:47800",
        "127.0.0.1:47800",
        "localhost:47800",
        "ws://[::1]:47800",
      ]) {
        calls.endpoint = endpoint;
        await expect(adoptDirectPairing(DIRECT)).rejects.toThrow(
          i18n.t("shell:pairingLinkErrors.directLinkInsecure"),
        );
      }
    }
    expect(calls.forgetSavedTarget).not.toHaveBeenCalled();
    expect(calls.setSecret).not.toHaveBeenCalled();
    expect(calls.restartOnOwnWayIn).not.toHaveBeenCalled();
    expect(i18n.t("shell:pairingLinkErrors.directLinkInsecure")).not.toContain("reind pair");
  });

  it("is taken over wss, the one socket the relay's policy allows", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    servedFrom("https://relay.example");
    calls.endpoint = "wss://atlas.example:47800";
    await adoptDirectPairing(DIRECT);
    expect(calls.setSecret).toHaveBeenCalledTimes(1);
  });

  it("is unchanged on the desktop and phone builds", async () => {
    servedFrom("https://relay.example");
    await adoptDirectPairing(DIRECT);
    expect(calls.setSecret).toHaveBeenCalledTimes(1);
    expect(calls.restartOnOwnWayIn).toHaveBeenCalledTimes(1);
  });

  it("leaves a name for what was written for the computer it replaces", async () => {
    servedFrom("https://relay.example");
    await adoptDirectPairing(DIRECT);
    expect(refusalOf("paired:pinned-key")).toMatchObject({ left: true, replaced: true });
    endRefusals(() => true);
  });
});
