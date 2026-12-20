import { describe, expect, it } from "vitest";

import {
  decodeBinaryRelayData,
  encodeBinaryRelayData,
  RELAY_BINARY_DATA,
  withBinaryRelayFrames,
} from "./relayFrames";

describe("binary relay data frames", () => {
  it("round-trips a data frame in the layout rein-protocol writes", () => {
    const payload = Uint8Array.from({ length: 300 }, (_, index) => index % 251);
    const bytes = encodeBinaryRelayData("c0ffee", payload);
    expect(bytes).not.toBeNull();
    expect(Array.from(bytes?.subarray(0, 8) ?? [])).toEqual([
      RELAY_BINARY_DATA,
      6,
      ...new TextEncoder().encode("c0ffee"),
    ]);
    expect(bytes?.length).toBe(2 + 6 + payload.length);
    const decoded = decodeBinaryRelayData(bytes as Uint8Array);
    expect(decoded?.connId).toBe("c0ffee");
    expect(Array.from(decoded?.payload ?? [])).toEqual(Array.from(payload));
  });

  it("refuses a conn_id it cannot carry and a malformed message", () => {
    expect(encodeBinaryRelayData("", new Uint8Array(1))).toBeNull();
    expect(encodeBinaryRelayData("x".repeat(129), new Uint8Array(1))).toBeNull();
    expect(decodeBinaryRelayData(new Uint8Array([]))).toBeNull();
    expect(decodeBinaryRelayData(new Uint8Array([2, 1, 99]))).toBeNull();
    expect(decodeBinaryRelayData(new Uint8Array([RELAY_BINARY_DATA, 0]))).toBeNull();
    expect(decodeBinaryRelayData(new Uint8Array([RELAY_BINARY_DATA, 4, 99]))).toBeNull();
    expect(decodeBinaryRelayData(new Uint8Array([RELAY_BINARY_DATA, 1, 0xff]))).toBeNull();
  });

  it("asks for binary frames on the minted URL, keeping its query", () => {
    expect(withBinaryRelayFrames("wss://relay.example/relay")).toBe(
      "wss://relay.example/relay?binary=1",
    );
    expect(withBinaryRelayFrames("wss://relay.example/relay?access_token=a&proof=b")).toBe(
      "wss://relay.example/relay?access_token=a&proof=b&binary=1",
    );
    expect(withBinaryRelayFrames("wss://relay.example/relay?a=1#x")).toBe(
      "wss://relay.example/relay?a=1&binary=1#x",
    );
  });
});
