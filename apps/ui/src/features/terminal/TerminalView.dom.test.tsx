// @vitest-environment jsdom

import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import { expectSkeletonLoad } from "@/test/loading";

// Stands in for the controller: like the real one it opens xterm inside the
// element and points xterm's input at the description it was given.
vi.mock("./terminal-controller", () => ({
  TerminalController: class {
    async start(options: { element: HTMLElement; inputDescribedBy?: string }) {
      const input = document.createElement("textarea");
      input.setAttribute("aria-label", "Terminal input");
      if (options.inputDescribedBy) {
        input.setAttribute("aria-describedby", options.inputDescribedBy);
      }
      options.element.append(input);
    }
    fit(): void {}
    send(): void {}
    dispose(): void {}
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
});
