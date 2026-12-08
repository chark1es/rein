// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { shareRoute, shareText } from "./share";

type Shell = { invoke: ReturnType<typeof vi.fn>; transformCallback: () => number };

function phoneShell(userAgent: string, invoke = vi.fn(async () => null)): Shell {
  const shell = { invoke, transformCallback: () => 1 };
  (window as unknown as { __TAURI_INTERNALS__?: Shell }).__TAURI_INTERNALS__ = shell;
  vi.stubGlobal("navigator", { ...navigator, userAgent, share: undefined });
  return shell;
}

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: Shell }).__TAURI_INTERNALS__;
  vi.unstubAllGlobals();
});

describe("the share sheet", () => {
  it("goes through the phone shell, which has no Web Share on Android", async () => {
    const shell = phoneShell("Mozilla/5.0 (Linux; Android 16) AppleWebKit");
    expect(shareRoute()).toBe("native");
    expect(await shareText("Done.", "Fix the login test")).toBe("shared");
    expect(shell.invoke).toHaveBeenCalledWith("share_text", {
      text: "Done.",
      title: "Fix the login test",
    });
  });

  it("reports a shell that could not open it", async () => {
    phoneShell(
      "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
      vi.fn(async () => {
        throw new Error("the share sheet has no screen to open on");
      }),
    );
    expect(await shareText("Done.")).toBe("failed");
  });

  it("is not offered in the desktop app", () => {
    const shell = { invoke: vi.fn(), transformCallback: () => 1 };
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = shell;
    vi.stubGlobal("navigator", {
      ...navigator,
      userAgent: "Mozilla/5.0 (Macintosh)",
      share: vi.fn(),
    });
    expect(shareRoute()).toBeNull();
  });
});
