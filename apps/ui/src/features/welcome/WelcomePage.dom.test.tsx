// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { HarnessSetupInfo } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import "@/lib/i18n";
import { getRemoteState, remoteStore } from "@/features/remote/remoteStore";
import { installPopupStubs } from "@/test/popups";
import { applyHarnessSetupEvent, resetWelcomeStoreForTests } from "./welcomeStore";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  getClient: () => ({ request }),
}));

import { WelcomePage } from "./WelcomePage";

await ensureNamespaces(["dialogs", "settings", "welcome"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

/** A row as the daemon sends it; an override of `undefined` leaves the field out. */
type Overrides = { [K in keyof HarnessSetupInfo]?: HarnessSetupInfo[K] | undefined };

function row(overrides: Overrides = {}): HarnessSetupInfo {
  const merged: Record<string, unknown> = {
    harness: "claude_code",
    installed: true,
    version: "2.1.0",
    signed_in: true,
    install_command: "curl -fsSL https://claude.ai/install.sh | bash",
    sign_in: { kind: "in_app" },
    ...overrides,
  };
  for (const key of Object.keys(merged)) {
    if (merged[key] === undefined) delete merged[key];
  }
  return merged as HarnessSetupInfo;
}

beforeEach(() => {
  request.mockReset();
  request.mockResolvedValue({ type: "ack" });
  remoteStore.setState({
    ...getRemoteState(),
    phase: "signed_in",
    user: { id: "user-1", email: "me@example.com", display_name: null, avatar_url: null },
    connectUrl: "https://rein.spwnd.dev",
    machines: [],
  });
});

describe("the Welcome page (ADR-116)", () => {
  it("shows what each agent needs and the exact installer it runs", () => {
    resetWelcomeStoreForTests({
      loaded: true,
      rows: [
        row({ harness: "claude_code", installed: false, version: undefined, signed_in: undefined }),
        row({ harness: "codex", signed_in: false }),
        row({
          harness: "opencode",
          signed_in: undefined,
          sign_in: { kind: "terminal", command: "opencode auth login" },
        }),
      ],
    });
    render(<WelcomePage />);
    expect(screen.getByText("Not installed")).toBeTruthy();
    expect(screen.getByText("curl -fsSL https://claude.ai/install.sh | bash")).toBeTruthy();
    expect(screen.getByText("Not signed in")).toBeTruthy();
    expect(screen.getByText("opencode auth login")).toBeTruthy();
    // OpenCode counts as ready, so the page offers to start.
    expect(screen.getByRole("button", { name: "Start using rein" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    expect(request).toHaveBeenCalledWith({ type: "install_harness", harness: "claude_code" });
  });

  it("walks a sign-in through its device code, or its pasted code", async () => {
    resetWelcomeStoreForTests({
      loaded: true,
      rows: [row({ harness: "codex", signed_in: false })],
    });
    render(<WelcomePage />);
    act(() => {
      applyHarnessSetupEvent({
        type: "started",
        harness: "codex",
        step: "sign_in",
        command: "codex login",
      });
      applyHarnessSetupEvent({
        type: "prompt",
        harness: "codex",
        prompt: {
          url: "https://auth.openai.com/codex/device",
          user_code: "WXYZ-9876",
          accepts_code: false,
        },
      });
    });
    expect(screen.getByText("Signing in…")).toBeTruthy();
    expect(screen.getByText("WXYZ-9876")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open sign-in page" })).toBeTruthy();
    expect(screen.queryByLabelText("Then paste the code the page shows:")).toBeNull();

    act(() => {
      applyHarnessSetupEvent({
        type: "prompt",
        harness: "codex",
        prompt: { url: "https://claude.ai/oauth", accepts_code: true },
      });
    });
    const input = screen.getByLabelText("Then paste the code the page shows:");
    fireEvent.change(input, { target: { value: "abc#123" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Finish" }));
    });
    expect(request).toHaveBeenCalledWith({
      type: "submit_harness_sign_in_code",
      harness: "codex",
      code: "abc#123",
    });

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(request).toHaveBeenCalledWith({ type: "cancel_harness_setup", harness: "codex" });
  });

  it("shows what the CLI said under a failed sign-in, when the daemon sent it", () => {
    resetWelcomeStoreForTests({
      loaded: true,
      rows: [row({ harness: "claude_code", signed_in: false })],
    });
    render(<WelcomePage />);
    act(() => {
      applyHarnessSetupEvent({
        type: "started",
        harness: "claude_code",
        step: "sign_in",
        command: "claude auth login",
      });
      applyHarnessSetupEvent({
        type: "output",
        harness: "claude_code",
        step: "sign_in",
        stream: "stderr",
        line: "Network error: the sign-in server did not answer",
      });
      applyHarnessSetupEvent({
        type: "finished",
        harness: "claude_code",
        step: "sign_in",
        outcome: "failed",
        message: "Claude Code could not finish signing in. Start sign-in again.",
        info: row({ harness: "claude_code", signed_in: false }),
      });
    });
    expect(
      screen.getByText("Claude Code could not finish signing in. Start sign-in again."),
    ).toBeTruthy();
    expect(screen.getByRole("log").textContent).toBe(
      "Network error: the sign-in server did not answer",
    );
  });

  it("puts the phone app's real download page and the web app in reach", () => {
    resetWelcomeStoreForTests({ loaded: true, rows: [row()] });
    render(<WelcomePage />);
    expect(
      screen.getByRole("img", { name: "QR code for the rein Android app download" }),
    ).toBeTruthy();
    expect(screen.getByText("rein.spwnd.dev/app/")).toBeTruthy();
    expect(screen.getByText("Signed in as me@example.com")).toBeTruthy();
  });
});
