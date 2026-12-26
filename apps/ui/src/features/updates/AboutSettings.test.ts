import { afterEach, describe, expect, it } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import type { AppUpdateState } from "@/lib/platform/appUpdate";

import { aboutStatus } from "./AboutSettings";

await ensureNamespaces(["settings"]);

function state(overrides: Partial<AppUpdateState> = {}): AppUpdateState {
  return {
    enabled: true,
    status: "downloaded",
    currentVersion: "1.0.0",
    availableVersion: "1.1.0",
    downloadedVersion: "1.1.0",
    releaseNotes: null,
    downloadPercent: 100,
    checkedAt: null,
    message: null,
    errorContext: null,
    canRetry: true,
    autoCheck: true,
    notAppliedVersion: null,
    revision: 0,
    ...overrides,
  };
}

afterEach(async () => {
  await setLocalePreference("en");
});

describe("aboutStatus", () => {
  it("says who turned updates off, and when the policy can't be read", async () => {
    await setLocalePreference("en");
    const off = { enabled: false, status: "disabled" } as const;
    expect(aboutStatus(state(off), null)).toBe("This build can't update itself.");
    expect(aboutStatus(state({ ...off, managedBy: "Example Corp" }), null)).toBe(
      "Example Corp manages rein updates on this computer.",
    );
    expect(aboutStatus(state({ ...off, policyUnreadable: true }), null)).toBe(
      "Updates are off: this computer's administrator policy can't be read.",
    );
  });

  it("says a download is ready", async () => {
    await setLocalePreference("en");
    expect(aboutStatus(state(), null)).toBe("rein 1.1.0 is downloaded and ready to install");
  });

  it("says an update did not install from startup, also when the check failed", async () => {
    await setLocalePreference("en");
    const relaunched = state({
      status: "idle",
      availableVersion: null,
      downloadedVersion: null,
      downloadPercent: null,
      notAppliedVersion: "1.1.0",
    });
    expect(aboutStatus(relaunched, null)).toBe("Update 1.1.0 didn't install");
    expect(aboutStatus({ ...relaunched, status: "error", errorContext: "check" }, null)).toBe(
      "Update 1.1.0 didn't install",
    );
    expect(aboutStatus({ ...relaunched, notAppliedVersion: null }, null)).toBe("Not checked yet");
  });

  it("names the newer release that did not download while the older one stays ready", async () => {
    await setLocalePreference("en");
    expect(aboutStatus(state({ availableVersion: "1.2.0", errorContext: "download" }), null)).toBe(
      "rein 1.2.0 did not download",
    );
  });
});
