import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setLocalePreference } from "@/lib/i18n";
import {
  browserDeviceName,
  deviceLabel,
  platformFromUserAgent,
  resetDeviceLabelForTests,
} from "./deviceName";

const UA = {
  chromeWindows:
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36",
  edgeWindows:
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36 Edg/131.0",
  safariIphone:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
  chromeIphone:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0 Mobile/15E148 Safari/604.1",
  safariIpad:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
  firefoxLinux: "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
  androidWebView:
    "Mozilla/5.0 (Linux; Android 15; Pixel 9 Build/AP4A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0 Mobile Safari/537.36",
};

beforeEach(() => {
  resetDeviceLabelForTests();
});

afterEach(async () => {
  vi.unstubAllGlobals();
  await setLocalePreference("en");
});

describe("a browser's device name (ADR-100)", () => {
  it("is the browser on the system it runs on", () => {
    expect(browserDeviceName(UA.chromeWindows)).toBe("Chrome on Windows");
    expect(browserDeviceName(UA.edgeWindows)).toBe("Edge on Windows");
    expect(browserDeviceName(UA.safariIphone)).toBe("Safari on iPhone");
    expect(browserDeviceName(UA.chromeIphone)).toBe("Chrome on iPhone");
    expect(browserDeviceName(UA.firefoxLinux)).toBe("Firefox on Linux");
    // iPadOS says it is a Mac; a touch screen says otherwise.
    expect(browserDeviceName(UA.safariIpad, 5)).toBe("Safari on iPad");
    expect(browserDeviceName(UA.safariIpad, 0)).toBe("Safari on Mac");
    expect(platformFromUserAgent(UA.safariIpad, 5)).toBe("ios");
  });

  it("is in the app's language", async () => {
    await setLocalePreference("es");
    expect(browserDeviceName(UA.chromeWindows)).toBe("Chrome en Windows");
  });

  it("is what the web app registers with, no shell to ask", async () => {
    vi.stubGlobal("window", {});
    vi.stubGlobal("navigator", { userAgent: UA.safariIphone, maxTouchPoints: 5 });
    await expect(deviceLabel()).resolves.toEqual({ name: "Safari on iPhone", platform: "ios" });
  });
});

describe("an app's device name", () => {
  function stubShell(invoke: (command: string) => Promise<unknown>, ua: string) {
    vi.stubGlobal("window", { __TAURI_INTERNALS__: { invoke } });
    vi.stubGlobal("navigator", { userAgent: ua, maxTouchPoints: 0 });
  }

  it("comes from the shell, never from the WebView's engine", async () => {
    // WebView2 on Windows says Edge; the computer is DAPHOKINGPC.
    const invoke = vi.fn(async () => ({ name: "DAPHOKINGPC", platform: "windows" }));
    stubShell(invoke, UA.edgeWindows);
    await expect(deviceLabel()).resolves.toEqual({ name: "DAPHOKINGPC", platform: "windows" });
    expect(invoke).toHaveBeenCalledWith("device_info");

    // Android's WebView says Chrome; the phone is a Pixel 9.
    resetDeviceLabelForTests();
    stubShell(async () => ({ name: "Pixel 9", platform: "android" }), UA.androidWebView);
    await expect(deviceLabel()).resolves.toEqual({ name: "Pixel 9", platform: "android" });
  });

  it("falls back to the platform's plain name when the shell can't say", async () => {
    stubShell(async () => {
      throw new Error("unknown command device_info");
    }, UA.androidWebView);
    await expect(deviceLabel()).resolves.toEqual({ name: "Android phone", platform: "android" });

    resetDeviceLabelForTests();
    stubShell(async () => ({ name: null, platform: "windows" }), UA.edgeWindows);
    const label = await deviceLabel();
    expect(label).toEqual({ name: "Windows PC", platform: "windows" });
    expect(label.name).not.toMatch(/Edge|Chrome/);
  });
});
