// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";

import { clearThreadSelection, startThreadSelectMode } from "@/features/threads/selection";
import { setLocalePreference } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { PhoneInbox } from "./PhoneInbox";

const initial = getState();

beforeAll(async () => {
  installPopupStubs();
  await setLocalePreference("en");
});
beforeEach(() => {
  store.setState({
    ...getState(),
    noComputer: false,
    loadingThreads: false,
    ui: { ...getState().ui, route: { kind: "inbox" } },
  });
});
afterEach(() => {
  act(() => clearThreadSelection());
  cleanup();
  store.setState(initial);
});

const fab = () => screen.queryByRole("button", { name: "New thread" });

describe("the phone inbox's New thread button", () => {
  it("floats after the list, not in the nav bar, and starts a thread", () => {
    const { container } = render(<PhoneInbox />);
    const button = fab();
    expect(button?.className).toBe("q-ph-fab");
    expect(container.querySelector(".q-ph-nav button")).toBeNull();
    expect(button?.previousElementSibling).toBe(container.querySelector(".q-ph-body"));

    if (button) fireEvent.click(button);
    const { newThreadOpen, newThreadChooserOpen } = getState().ui;
    expect(newThreadOpen || newThreadChooserOpen).toBe(true);
  });

  it("steps aside while threads are being selected (ADR-146)", () => {
    render(<PhoneInbox />);
    act(() => startThreadSelectMode());
    expect(fab()).toBeNull();
    act(() => clearThreadSelection());
    expect(fab()).not.toBeNull();
  });
});
