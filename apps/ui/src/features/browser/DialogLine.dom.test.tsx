// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const answers = vi.hoisted(() => ({ given: [] as unknown[][] }));
vi.mock("./controller", () => ({
  answerDialog: async (...args: unknown[]) => {
    answers.given.push(args);
    return true;
  },
}));

import { ensureNamespaces } from "@/lib/i18n";
import { DialogLine } from "./DialogLine";
import { addTab, type BrowserTab, EMPTY, type PageDialog } from "./tabs";

await ensureNamespaces(["browser"]);

function tab(control: BrowserTab["control"]): BrowserTab {
  const state = addTab(EMPTY, { id: "a", threadId: "t1", owner: "agent", url: "x", control });
  return state?.tabs[0] as BrowserTab;
}
const dialog = (kind: PageDialog["kind"]): PageDialog => ({
  id: 7,
  kind,
  message: "Your name?",
  defaultText: kind === "prompt" ? "Ada" : null,
});

beforeEach(() => {
  answers.given = [];
});
afterEach(cleanup);

describe("a dialog of an agent's page", () => {
  it("is the agent's to answer while it has the tab", () => {
    render(<DialogLine tab={tab("agent")} dialog={dialog("confirm")} />);
    expect(screen.getByRole("alert").textContent).toContain("The page asks: Your name?");
    expect(screen.queryAllByRole("button")).toEqual([]);
  });

  it("is answered by the person once they have control", () => {
    render(<DialogLine tab={tab("person")} dialog={dialog("prompt")} />);
    const field = screen.getByRole("textbox", { name: "Answer" });
    expect((field as HTMLInputElement).value).toBe("Ada");
    fireEvent.change(field, { target: { value: "Grace" } });
    fireEvent.click(screen.getByRole("button", { name: "OK" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(answers.given).toEqual([
      ["a", 7, true, "Grace"],
      ["a", 7, false, null],
    ]);
  });

  it("asks nothing for an alert but to go on", () => {
    render(<DialogLine tab={tab("person")} dialog={dialog("alert")} />);
    expect(screen.getAllByRole("button").map((button) => button.textContent)).toEqual(["OK"]);
  });
});
