// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import { expectSkeletonLoad } from "@/test/loading";

const controllers = vi.hoisted(() => ({
  /** The last controller's status callback, to act like the session changing. */
  onStatus: null as null | ((status: { phase: string; message?: string; hint?: string }) => void),
  pasted: [] as string[],
  retryAttach: vi.fn(() => true),
  dispose: vi.fn(),
}));

// Stands in for the controller: like the real one it opens xterm inside the
// element and points xterm's input at the description it was given.
vi.mock("./terminal-controller", () => ({
  TerminalController: class {
    async start(options: {
      element: HTMLElement;
      inputDescribedBy?: string;
      onStatus?: (status: { phase: string }) => void;
    }) {
      const input = document.createElement("textarea");
      input.setAttribute("aria-label", "Terminal input");
      if (options.inputDescribedBy) {
        input.setAttribute("aria-describedby", options.inputDescribedBy);
      }
      options.element.append(input);
      controllers.onStatus = options.onStatus ?? null;
    }
    fit(): void {}
    send(): void {}
    paste(text: string): void {
      controllers.pasted.push(text);
    }
    retryAttach = controllers.retryAttach;
    dispose = controllers.dispose;
  },
}));

import { TerminalView } from "./TerminalView";

await ensureNamespaces(["commands", "settings"]);

const client = {
  onStatus: () => () => undefined,
  reconnectNow: () => undefined,
} as unknown as ReinClient;

afterEach(() => {
  cleanup();
  resetAllBindings();
});

describe("TerminalView", () => {
  it("describes xterm's input with the way back to the terminal controls", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    const input = await screen.findByRole("textbox", { name: "Terminal input" });
    const id = input.getAttribute("aria-describedby");
    await waitFor(() => expect(id && document.getElementById(id)).toBeTruthy());
    expect(document.getElementById(id as string)?.textContent).toBe(
      "Ctrl+Shift+F6 to reach terminal controls",
    );
  });

  it("says where to set a shortcut when every default chord is taken", async () => {
    rebind("terminal.focusControls", "mod+shift+f9");
    rebind("sidebar.toggle", "mod+shift+f6");
    rebind("panel.toggle", "mod+shift+f7");
    rebind("view.toggle", "mod+shift+f8");
    resetBinding("terminal.focusControls");
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    const input = await screen.findByRole("textbox", { name: "Terminal input" });
    const id = input.getAttribute("aria-describedby") as string;
    expect(document.getElementById(id)?.textContent).toBe(
      "Shift+Tab to reach terminal controls · set a shortcut in Settings → Shortcuts",
    );
  });

  it("holds a prompt-shaped placeholder while the shell opens, with no words", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await expectSkeletonLoad("Opening shell…");
  });

  it("keeps the terminal on screen and says so quietly while it reconnects", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    act(() => controllers.onStatus?.({ phase: "attached" }));
    act(() =>
      controllers.onStatus?.({
        phase: "reconnecting",
        message: "Reconnecting. The shell keeps running.",
      }),
    );
    expect(screen.getByRole("status").textContent).toBe("Reconnecting. The shell keeps running.");
    // No overlay and no button: xterm stays readable and it attaches by itself.
    expect(screen.queryByText("The daemon is offline.")).toBeNull();
    expect(screen.queryByRole("button", { name: "Reconnect" })).toBeNull();
  });

  it("says a terminal closed while away and offers no new shell", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    act(() =>
      controllers.onStatus?.({
        phase: "closed",
        message: "This terminal closed while you were away.",
        hint: "Close this tab and open a new terminal.",
      }),
    );
    expect(screen.getByRole("status").textContent).toBe(
      "This terminal closed while you were away. Close this tab and open a new terminal.",
    );
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("uses the existing viewer on Try again when the shell is known", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    controllers.dispose.mockClear();
    act(() => controllers.onStatus?.({ phase: "error" }));
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(controllers.retryAttach).toHaveBeenCalledOnce();
    expect(controllers.dispose).not.toHaveBeenCalled();
  });

  it("pastes from the key row the way xterm pastes", async () => {
    controllers.pasted.length = 0;
    Object.defineProperty(navigator, "clipboard", {
      value: { readText: async () => "echo one\necho two" },
      configurable: true,
    });
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    fireEvent.click(screen.getByRole("button", { name: "Paste" }));
    await waitFor(() => expect(controllers.pasted).toEqual(["echo one\necho two"]));
  });
});
