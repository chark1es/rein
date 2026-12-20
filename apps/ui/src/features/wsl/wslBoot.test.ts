// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createLocalClient, isLoopbackConnector, readBootConfig } from "@/lib/client/config";
import { forgetSecret, peekSecret, rememberSecret } from "@/lib/platform/secrets";

const PAIRING_URI_KEY = "rein.secure.pairing-uri";
const TOKEN_KEY = "rein.token";
const PINNED_DAEMON_KEY = "rein.secure.daemon-pub";

/**
 * The desktop shell writes this boot URL itself (ADR-220), so only there does
 * the address bar choose the daemon; a browser tab only offers it (ADR-230).
 */
function asDesktopShell(on: boolean): void {
  const target = window as unknown as { __TAURI_INTERNALS__?: unknown };
  if (on) target.__TAURI_INTERNALS__ = { invoke: async () => null, transformCallback: () => 0 };
  else delete target.__TAURI_INTERNALS__;
}

describe("WSL-only primary boot precedence over saved direct pairing (ADR-179)", () => {
  const originalUrl = window.location.href;

  beforeEach(() => {
    asDesktopShell(true);
    forgetSecret(PAIRING_URI_KEY);
    forgetSecret(TOKEN_KEY);
    forgetSecret(PINNED_DAEMON_KEY);
    localStorage.clear();
    window.history.replaceState({}, "", "/");
  });

  afterEach(() => {
    forgetSecret(PAIRING_URI_KEY);
    forgetSecret(TOKEN_KEY);
    forgetSecret(PINNED_DAEMON_KEY);
    localStorage.clear();
    window.history.replaceState({}, "", originalUrl);
    asDesktopShell(false);
    vi.restoreAllMocks();
  });

  it("uses the shell-provided WSL-only primary over a pre-existing LAN pairing and preserves the pairing for switching back", () => {
    // Pre-existing saved direct LAN pairing + pinned daemon identity in storage.
    const savedPairing = "rein://pair?url=wss%3A%2F%2Flan.example%3A47800%2Fsecure&k=abc";
    rememberSecret(PAIRING_URI_KEY, savedPairing);
    rememberSecret(PINNED_DAEMON_KEY, "pinned-lan-public-key");
    localStorage.setItem("rein.secure.daemon-pub", "pinned-lan-public-key");

    // Desktop boots in WSL-only mode with explicit `wsl_primary` + loopback daemon + token.
    window.history.replaceState(
      {},
      "",
      "/?daemon=ws%3A%2F%2F127.0.0.1%3A47801%2Fws&token=tok-wsl-only&wsl_primary=Ubuntu",
    );

    const wslBoot = readBootConfig();
    expect(wslBoot.wslPrimary).toBe("Ubuntu");
    expect(wslBoot.daemonUrl).toBe("ws://127.0.0.1:47801/ws");
    expect(wslBoot.token).toBe("tok-wsl-only");
    expect(wslBoot.localSecure).toBe(false);

    const wslClient = createLocalClient(wslBoot);
    expect(isLoopbackConnector(wslClient)).toBe(true);

    // The saved LAN pairing was NOT deleted or overwritten.
    expect(peekSecret(PAIRING_URI_KEY)).toBe(savedPairing);
    expect(peekSecret(PINNED_DAEMON_KEY)).toBe("pinned-lan-public-key");

    // Switching WSL-only off and relaunching without `wsl_primary` restores the saved pairing.
    window.history.replaceState({}, "", "/?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-win");
    const backToNormal = readBootConfig();
    expect(backToNormal.wslPrimary).toBeNull();
    expect(backToNormal.localSecure).toBe(true);
    expect(backToNormal.pairing).toBe(savedPairing);
  });

  it("never lets wsl_primary bypass localSecure when daemonUrl is not loopback or token is empty", () => {
    const savedPairing = "rein://pair?url=wss%3A%2F%2Flan.example%3A47800%2Fsecure&k=abc";
    rememberSecret(PAIRING_URI_KEY, savedPairing);

    // Non-loopback URL must be rejected.
    window.history.replaceState(
      {},
      "",
      "/?daemon=wss%3A%2F%2Fevil.example%2Fws&token=tok&wsl_primary=Ubuntu",
    );
    const nonLoopback = readBootConfig();
    expect(nonLoopback.wslPrimary).toBeNull();
    expect(nonLoopback.localSecure).toBe(true);

    // Missing/empty token must be rejected.
    window.history.replaceState(
      {},
      "",
      "/?daemon=ws%3A%2F%2F127.0.0.1%3A47801%2Fws&wsl_primary=Ubuntu",
    );
    const noToken = readBootConfig();
    expect(noToken.wslPrimary).toBeNull();
    expect(noToken.localSecure).toBe(true);
  });

  it("takes nothing from the same URL in a browser tab, which anything can link to", () => {
    asDesktopShell(false);
    window.history.replaceState(
      {},
      "",
      "/?daemon=ws%3A%2F%2F127.0.0.1%3A47801%2Fws&token=tok-wsl-only&wsl_primary=Ubuntu",
    );
    const browser = readBootConfig();
    expect(browser.wslPrimary).toBeNull();
    expect(browser.daemonUrl).toBeNull();
    expect(browser.token).toBeNull();
  });
});
