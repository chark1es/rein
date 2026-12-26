// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  ui: { newThreadOpen: false, newThreadPreset: null as unknown },
}));
const calls = vi.hoisted(() => ({ startNewThreadIn: vi.fn(), openNewChat: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getState: () => store,
  openNewChat: calls.openNewChat,
  pushToast: vi.fn(),
}));

const group = {
  key: "api",
  name: "api",
  members: [
    { machine: "local", path: "/code/api", project: { repo: "github.com/acme/api", name: "api" } },
  ],
};
vi.mock("@/features/projects/store", () => ({
  useProjectGroups: () => [group],
  useProjectListsLoading: () => false,
  startNewThreadIn: calls.startNewThreadIn,
}));

// The picker as plain buttons: these cases are about the choice, not its popup.
vi.mock("@/components/common/ChipSelect", () => ({
  ChipSelect: (props: {
    label: string;
    value: string;
    options: { value: string; label: ReactNode }[];
    onChange: (value: string) => void;
  }) => (
    <fieldset aria-label={props.label} data-value={props.value}>
      {props.options.map((option) => (
        <button type="button" key={option.value} onClick={() => props.onChange(option.value)}>
          {option.label}
        </button>
      ))}
    </fieldset>
  ),
}));

import { ensureNamespaces } from "@/lib/i18n";
import {
  acceptedPromptLink,
  currentPromptLink,
  offerPromptLink,
  resetPromptLinksForTests,
} from "./offers";
import { PromptLinkReview } from "./PromptLinkReview";

await ensureNamespaces(["navigation"]);

const opens = () => {
  store.ui = { newThreadOpen: true, newThreadPreset: { host: "h" } };
  return true;
};

afterEach(() => {
  cleanup();
  resetPromptLinksForTests();
  store.ui = { newThreadOpen: false, newThreadPreset: null };
  calls.startNewThreadIn.mockReset();
  calls.openNewChat.mockReset();
});

function show(raw: string) {
  render(<PromptLinkReview />);
  act(() => void offerPromptLink(raw));
}

describe("reviewing a prompt link", () => {
  it("shows everything the link asks for and opens nothing by itself", () => {
    show("rein://new-thread?prompt=Delete%20it%20all&repo=acme%2Fapi&harness=codex&model=gpt-x");
    expect(screen.getByRole("region", { name: "Prompt" }).textContent).toBe("Delete it all");
    expect(screen.getByText("acme/api")).toBeTruthy();
    expect(screen.getByText("gpt-x on Codex")).toBeTruthy();
    expect(calls.startNewThreadIn).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
  });

  it("opens a draft in the matching project only when the person says so", () => {
    calls.startNewThreadIn.mockImplementation(opens);
    show("rein://new-thread?prompt=Fix&repo=acme%2Fapi");
    fireEvent.click(screen.getByRole("button", { name: "Open draft" }));
    expect(calls.startNewThreadIn).toHaveBeenCalledWith(group);
    expect(acceptedPromptLink()).toMatchObject({
      target: store.ui.newThreadPreset,
      link: { prompt: "Fix" },
    });
    expect(currentPromptLink()).toBeNull();
  });

  it("cancels without touching anything", () => {
    show("rein://new-thread?prompt=Fix");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(currentPromptLink()).toBeNull();
    expect(acceptedPromptLink()).toBeNull();
    expect(calls.openNewChat).not.toHaveBeenCalled();
  });

  it("asks where to open a repository that is not here, and adds nothing", () => {
    show("rein://new-thread?prompt=Fix&repo=acme%2Fother");
    expect(screen.getByText(/None of your projects is clearly acme\/other/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open draft" })).toHaveProperty("disabled", true);
  });

  it("keeps the review open when no draft could open", () => {
    calls.openNewChat.mockReturnValue(false);
    show("rein://new-thread?prompt=Fix");
    fireEvent.click(screen.getByRole("button", { name: "Open draft" }));
    expect(currentPromptLink()).not.toBeNull();
    expect(acceptedPromptLink()).toBeNull();
  });

  it("starts over for the next link, even one with the same prompt", () => {
    calls.startNewThreadIn.mockImplementation(opens);
    show("rein://new-thread?prompt=Fix");
    act(() => void offerPromptLink("rein://new-thread?prompt=Fix&repo=acme%2Fother"));
    // The first names no repository; the person picks a project for it.
    fireEvent.click(screen.getByRole("button", { name: "api" }));
    fireEvent.click(screen.getByRole("button", { name: "Open draft" }));
    expect(calls.startNewThreadIn).toHaveBeenCalledTimes(1);
    // The second names a repository that is not here: nothing is picked for it.
    expect(screen.getByText("acme/other")).toBeTruthy();
    expect(screen.getByRole("group").getAttribute("data-value")).toBe("");
    expect(screen.getByRole("button", { name: "Open draft" })).toHaveProperty("disabled", true);
  });

  it("says why a broken link cannot be used", () => {
    show("rein://new-thread?prompt=a&prompt=b");
    expect(screen.getByText("This prompt link cannot be used")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open draft" })).toBeNull();
  });
});
