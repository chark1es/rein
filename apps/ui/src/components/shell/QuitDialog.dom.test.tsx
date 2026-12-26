// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { QuitQuestion } from "./QuitQuestion";

await ensureNamespaces(["shell", "common"]);

/** The desktop shell, which asks through one event and hears the answers. */
let ask: (turns: number) => void = () => undefined;
const invoke = vi.fn();
const answers = () =>
  invoke.mock.calls.filter(([name]) => name === "shell_quit_answer").map(([, args]) => args.answer);

beforeEach(() => {
  let listener: (message: { payload: { turns: number } }) => void = () => undefined;
  ask = (turns) => act(() => listener({ payload: { turns } }));
  invoke.mockReset().mockResolvedValue(1);
  vi.stubGlobal("__TAURI_INTERNALS__", {
    invoke,
    transformCallback: (callback: typeof listener) => {
      listener = callback;
      return 1;
    },
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

async function asked(turns: number) {
  render(<QuitQuestion />);
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "plugin:event|listen",
      expect.objectContaining({ event: "rein://quit-question" }),
    ),
  );
  ask(turns);
  await screen.findByText("Quit rein?");
}

describe("quitting while agents run (ADR-261)", () => {
  it("says how many would stop and tells the shell it is on screen", async () => {
    await asked(2);
    expect(
      screen.getByText("2 agents are working on this computer. Quitting stops them."),
    ).toBeTruthy();
    expect(answers()).toEqual(["shown"]);
  });

  it.each([
    ["Keep running", "keep"],
    ["Quit", "quit"],
  ])("answers with %s", async (name, answer) => {
    await asked(1);
    fireEvent.click(screen.getByRole("button", { name }));
    await waitFor(() => expect(answers()).toEqual(["shown", answer]));
    await waitFor(() => expect(screen.queryByText("Quit rein?")).toBeNull());
  });

  it("changes nothing on Escape, and can ask again", async () => {
    await asked(1);
    fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape", code: "Escape" });
    await waitFor(() => expect(answers()).toEqual(["shown", "cancel"]));
    ask(3);
    await screen.findByText("3 agents are working on this computer. Quitting stops them.");
    expect(answers()).toEqual(["shown", "cancel", "shown"]);
  });

  it("puts the focus on Keep running", async () => {
    await asked(1);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Keep running" })),
    );
  });
});
