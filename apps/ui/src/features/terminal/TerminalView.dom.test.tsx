// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { rebind } from "@/lib/keybindingLabels";
import { resetAllBindings, resetBinding } from "@/lib/keybindings";
import { setTerminalScreenReader } from "@/lib/terminalTheme";
import { expectSkeletonLoad } from "@/test/loading";

const controllers = vi.hoisted(() => ({
  /** The last controller's status callback, to act like the session changing. */
  onStatus: null as null | ((status: { phase: string; message?: string; hint?: string }) => void),
  pasted: [] as string[],
  retryAttach: vi.fn(() => true),
  dispose: vi.fn(),
  /** The last controller's options, for its other callbacks. */
  options: null as null | {
    cwd: string;
    attachTo?: string | null;
    onTerminal?: (terminalId: string) => void;
    onCtrlUsed?: () => void;
    onSelection?: (selection: { text: string; left: number; bottom: number } | null) => void;
  },
  armed: [] as boolean[],
  arrows: [] as Array<[string, boolean]>,
  starts: 0,
  screenReader: [] as boolean[],
}));

const appended = vi.hoisted(() => vi.fn());
const toasts = vi.hoisted(() => [] as string[]);
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  appendToComposer: appended,
}));
vi.mock("@/lib/toast", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/toast")>()),
  pushToast: (toast: { title: string }) => {
    toasts.push(toast.title);
    return toast.title;
  },
}));

// Stands in for the controller: like the real one it opens xterm inside the
// element and points xterm's input at the description it was given.
vi.mock("./terminal-controller", async () => {
  const { TerminalClipboard } = await import("./terminal-clipboard");
  return {
    TerminalController: class {
      clipboard = new TerminalClipboard((text) => this.paste(text));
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
        controllers.options = options as unknown as typeof controllers.options;
        controllers.starts += 1;
      }
      armCtrl(armed: boolean): void {
        controllers.armed.push(armed);
      }
      sendArrow(direction: string, ctrl: boolean): void {
        controllers.arrows.push([direction, ctrl]);
      }
      setScreenReader(on: boolean): void {
        controllers.screenReader.push(on);
      }
      clearSelection(): void {}
      fit(): void {}
      send(): void {}
      paste(text: string): void {
        controllers.pasted.push(text);
      }
      retryAttach = controllers.retryAttach;
      dispose() {
        this.clipboard.cancel();
        controllers.dispose();
      }
    },
  };
});

import { TerminalView } from "./TerminalView";

await ensureNamespaces(["commands", "settings", "thread"]);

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

  it("keeps the shell it opened when the thread's folder changes or it starts over", async () => {
    const view = render(
      <TerminalView client={client} threadId="thread_1" host="host_1" cwd="/a" active />,
    );
    await screen.findByRole("textbox", { name: "Terminal input" });
    expect(controllers.options?.attachTo).toBeNull();
    act(() => controllers.options?.onTerminal?.("term_1"));
    const starts = controllers.starts;
    view.rerender(
      <TerminalView client={client} threadId="thread_1" host="host_1" cwd="/b" active />,
    );
    expect(controllers.starts).toBe(starts);

    // Even a new controller goes back to the same shell.
    view.rerender(
      <TerminalView client={client} threadId="thread_1" host="host_2" cwd="/b" active />,
    );
    expect(controllers.options?.attachTo).toBe("term_1");
  });

  it("arms Ctrl for the next character and turns it off once it was used", async () => {
    controllers.armed.length = 0;
    controllers.arrows.length = 0;
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    const ctrl = screen.getByRole("button", { name: "Ctrl" });
    fireEvent.click(ctrl);
    expect(controllers.armed).toEqual([true]);
    expect(ctrl.getAttribute("aria-pressed")).toBe("true");
    act(() => controllers.options?.onCtrlUsed?.());
    expect(ctrl.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(ctrl);
    fireEvent.click(screen.getByRole("button", { name: "Left arrow" }));
    fireEvent.click(screen.getByRole("button", { name: "Up arrow" }));
    expect(controllers.arrows).toEqual([
      ["D", true],
      ["A", false],
    ]);
    expect(controllers.armed.at(-1)).toBe(false);
  });

  it("does not take focus from the terminal when a key is tapped", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    // `false`: the default, which moves focus, was prevented.
    expect(fireEvent.mouseDown(screen.getByRole("button", { name: "Esc" }))).toBe(false);
  });

  it("adds a selection to the thread's draft as a code block", async () => {
    appended.mockClear();
    render(
      <TerminalView
        client={client}
        threadId="thread_1"
        host="host_1"
        cwd="/tmp"
        name="zsh"
        active
      />,
    );
    await screen.findByRole("textbox", { name: "Terminal input" });
    act(() => controllers.options?.onSelection?.({ text: "npm ERR!", left: 100, bottom: 40 }));
    fireEvent.click(screen.getByRole("button", { name: "Add to chat" }));
    expect(appended).toHaveBeenCalledExactlyOnceWith(
      "thread_1",
      "From the terminal (zsh):\n```\nnpm ERR!\n```\n\n",
    );
    expect(screen.queryByRole("button", { name: "Add to chat" })).toBeNull();
  });

  it("follows the screen reader switch while it is open", async () => {
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    act(() => setTerminalScreenReader(true));
    expect(controllers.screenReader.at(-1)).toBe(true);
    act(() => setTerminalScreenReader(false));
    expect(controllers.screenReader.at(-1)).toBe(false);
  });

  it("says so when the clipboard cannot be read", async () => {
    toasts.length = 0;
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    render(<TerminalView client={client} threadId={null} host="host_1" cwd="/tmp" active />);
    await screen.findByRole("textbox", { name: "Terminal input" });
    fireEvent.click(screen.getByRole("button", { name: "Paste" }));
    await waitFor(() => expect(toasts).toEqual(["Can’t read the clipboard"]));
  });

  it("cancels a pending key row paste across hide and controller replacement", async () => {
    controllers.pasted.length = 0;
    toasts.length = 0;
    const read = Promise.withResolvers<string>();
    Object.defineProperty(navigator, "clipboard", {
      value: { readText: () => read.promise },
      configurable: true,
    });
    const view = (active: boolean, host = "host_1") => (
      <TerminalView client={client} threadId={null} host={host} cwd="/tmp" active={active} />
    );
    const { rerender } = render(view(true));
    fireEvent.click(await screen.findByRole("button", { name: "Paste" }));
    rerender(view(false));
    rerender(view(true));
    fireEvent.click(screen.getByRole("button", { name: "Paste" }));
    rerender(view(true, "host_2"));
    await act(async () => read.resolve("old command"));
    expect(controllers.pasted).toEqual([]);
    expect(toasts).toEqual(["Paste cancelled", "Paste cancelled"]);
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
