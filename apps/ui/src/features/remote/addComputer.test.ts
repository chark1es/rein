// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import { readAddInput } from "./addComputer";

const CONNECT =
  "rein://pair?c=https%3A%2F%2Frelay.example&m=m-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&e=1999999999";
const DIRECT = "rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=abcd&p=one-time";
const DAEMON = "rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok";

describe("what Add a computer does with a scan or a paste", () => {
  it("routes a rein-connect pairing and a direct LAN/Tailscale pairing", () => {
    expect(readAddInput(CONNECT)).toEqual({ kind: "connect", raw: CONNECT });
    expect(readAddInput(`  ${DIRECT}\n`)).toEqual({ kind: "direct", raw: DIRECT });
  });

  it("reads the 8-character code however it was typed", () => {
    expect(readAddInput("abcd-efgh")).toEqual({ kind: "code", code: "ABCD-EFGH" });
    expect(readAddInput("ABCD EFGH")).toEqual({ kind: "code", code: "ABCD-EFGH" });
    expect(readAddInput("abcdefgh")).toEqual({ kind: "code", code: "ABCD-EFGH" });
    expect(readAddInput("ABCD-EFG")).toEqual({ kind: "invalid", reason: "notCode" });
  });

  it("takes a daemon URL and token only in a debug build", () => {
    expect(readAddInput(DAEMON, true)).toEqual({
      kind: "daemon",
      daemon: "ws://127.0.0.1:47800/ws",
      token: "tok",
    });
    expect(readAddInput(DAEMON, false)).toEqual({ kind: "invalid", reason: "daemonLinkDevOnly" });
    expect(readAddInput("rein://connect?daemon=ws%3A%2F%2Fx", true)).toEqual({
      kind: "invalid",
      reason: "missingDaemonOrToken",
    });
  });

  it("refuses links that are not pairings", () => {
    expect(readAddInput("rein://callback?code=c&state=s")).toEqual({
      kind: "invalid",
      reason: "notPairingLink",
    });
    expect(readAddInput("rein://thread/th_1")).toEqual({
      kind: "invalid",
      reason: "notPairingLink",
    });
    expect(readAddInput("https://example.com/pair")).toEqual({
      kind: "invalid",
      reason: "notPairingLink",
    });
    expect(readAddInput("   ")).toEqual({ kind: "empty" });
  });
});
