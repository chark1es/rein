// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import { cancelScan, ScanCancelledError, scanQrCode } from "./scanner";

afterEach(() => {
  vi.unstubAllGlobals();
});

function stubPlugin(scan: () => Promise<unknown>) {
  const invoke = vi.fn(async (command: string, _args?: Record<string, unknown>) => {
    if (command === "plugin:barcode-scanner|request_permissions") return { camera: "granted" };
    if (command === "plugin:barcode-scanner|scan") return scan();
    return null;
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  return invoke;
}

describe("the pairing QR scanner", () => {
  it("runs windowed, so the screen can draw Cancel over the camera", async () => {
    const invoke = stubPlugin(async () => ({ content: " rein://pair?c=x \n" }));
    const onOpen = vi.fn();

    await expect(scanQrCode({ onOpen })).resolves.toBe("rein://pair?c=x");

    expect(onOpen).toHaveBeenCalledOnce();
    expect(invoke).toHaveBeenCalledWith("plugin:barcode-scanner|scan", {
      windowed: true,
      formats: ["QR_CODE"],
    });
  });

  it("reads the plugin's cancel as the person closing the camera, not a failure", async () => {
    // Android and iOS both reject the pending scan with "cancelled".
    stubPlugin(async () => {
      throw "cancelled";
    });
    await expect(scanQrCode()).rejects.toBeInstanceOf(ScanCancelledError);

    stubPlugin(async () => {
      throw { message: "cancelled" };
    });
    await expect(scanQrCode()).rejects.toBeInstanceOf(ScanCancelledError);

    stubPlugin(async () => {
      throw new Error("camera unavailable");
    });
    await expect(scanQrCode()).rejects.toThrow("camera unavailable");
  });

  it("closes the camera through the plugin", async () => {
    const invoke = stubPlugin(async () => ({ content: "" }));
    await cancelScan();
    expect(invoke).toHaveBeenCalledWith("plugin:barcode-scanner|cancel");
  });
});
