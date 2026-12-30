// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "./menu";
import { HeldButton, SpotTip } from "./tips";
import { Tip } from "./tooltip";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("Tip", () => {
  it("keeps the control's own name, element and handlers", () => {
    const onClick = vi.fn();
    render(
      <Tip label="Settings">
        <button type="button" aria-label="Settings" className="q-ibtn" onClick={onClick}>
          <svg aria-hidden="true" />
        </button>
      </Tip>,
    );
    const button = screen.getByRole("button", { name: "Settings" });
    expect(button.className).toContain("q-ibtn");
    fireEvent.click(button);
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("names an icon-only control that has no name of its own", async () => {
    render(
      <Tip label="New thread">
        <button type="button">
          <svg aria-hidden="true" />
        </button>
      </Tip>,
    );
    await waitFor(() => {
      const label = screen.getByRole("button").getAttribute("aria-labelledby");
      expect(label && document.getElementById(label)?.textContent).toBe("New thread");
    });
  });

  it("opens on keyboard focus with the shortcut", async () => {
    render(
      <Tip label="Search" keys="Ctrl K">
        <button type="button" aria-label="Search" />
      </Tip>,
    );
    fireEvent.keyDown(document.body, { key: "Tab" });
    await act(async () => {
      screen.getByRole("button", { name: "Search" }).focus();
    });
    const tooltip = await screen.findByRole("tooltip");
    expect(tooltip.textContent).toContain("Search");
    expect(tooltip.querySelectorAll("kbd")).toHaveLength(2);
  });

  it("waits about 300 ms on hover before opening", async () => {
    vi.useFakeTimers();
    render(
      <Tip label="Close panel">
        <button type="button" aria-label="Close panel" />
      </Tip>,
    );
    const button = screen.getByRole("button", { name: "Close panel" });
    fireEvent.pointerEnter(button, { pointerType: "mouse" });
    fireEvent.pointerMove(button, { pointerType: "mouse" });
    await act(async () => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.queryByRole("tooltip")?.hasAttribute("data-open") ?? false).toBe(false);
    await act(async () => {
      vi.advanceTimersByTime(150);
    });
    expect(screen.getByRole("tooltip", { hidden: true }).hasAttribute("data-open")).toBe(true);
  });

  it("composes with a menu trigger: the menu still opens and the tooltip still shows", async () => {
    render(
      <Menu>
        <Tip label="Sort projects">
          <MenuTrigger aria-label="Sort">
            <svg aria-hidden="true" />
          </MenuTrigger>
        </Tip>
        <MenuContent>
          <MenuItem>By name</MenuItem>
        </MenuContent>
      </Menu>,
    );
    const trigger = screen.getByRole("button", { name: "Sort" });
    expect(trigger.getAttribute("aria-describedby")).toBe(
      screen.getByRole("tooltip", { hidden: true }).id,
    );
    vi.useFakeTimers();
    fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
    fireEvent.pointerMove(trigger, { pointerType: "mouse" });
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    const tooltip = screen.getByRole("tooltip", { hidden: true });
    expect(tooltip.hasAttribute("data-open")).toBe(true);
    expect(tooltip.textContent).toContain("Sort projects");
    vi.useRealTimers();
    await act(async () => {
      fireEvent.click(trigger);
    });
    expect(await screen.findByRole("menuitem", { name: "By name" })).toBeTruthy();
    expect(trigger.getAttribute("aria-haspopup")).toBe("menu");
  });

  it("mounts a lazy tip only while it shows, and says it to a screen reader all along", async () => {
    render(
      <Tip lazy label="src/main.ts">
        <button type="button">main.ts</button>
      </Tip>,
    );
    const button = screen.getByRole("button", { name: "main.ts" });
    expect(screen.queryByRole("tooltip", { hidden: true })).toBeNull();
    expect(button.getAttribute("aria-description")).toBe("src/main.ts");
    fireEvent.keyDown(document.body, { key: "Tab" });
    await act(async () => button.focus());
    expect((await screen.findByRole("tooltip")).textContent).toBe("src/main.ts");
  });

  it("does not say twice what the control is already called", () => {
    render(
      <Tip lazy label="Mention">
        <button type="button" aria-label="Mention" />
      </Tip>,
    );
    expect(screen.getByRole("button").hasAttribute("aria-description")).toBe(false);
  });
});

describe("HeldButton", () => {
  const draw = (reason: string | null, onClick: () => void) => (
    <HeldButton reason={reason} tip="Send it" onClick={onClick}>
      Send
    </HeldButton>
  );

  it("can be reached while it is held, says why, and does nothing", async () => {
    const onClick = vi.fn();
    const view = render(draw("Write something first", onClick));
    const button = screen.getByRole<HTMLButtonElement>("button", { name: "Send" });
    expect(button.disabled).toBe(false);
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(button.getAttribute("aria-description")).toBe("Write something first");
    fireEvent.keyDown(document.body, { key: "Tab" });
    await act(async () => button.focus());
    expect((await screen.findByRole("tooltip")).textContent).toBe("Write something first");
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();

    // The same button once nothing holds it, so the focus stays on it.
    view.rerender(draw(null, onClick));
    expect(document.activeElement).toBe(button);
    expect(button.hasAttribute("aria-disabled")).toBe(false);
    fireEvent.click(button);
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("never submits a form while it is held", () => {
    const onSubmit = vi.fn((event: { preventDefault: () => void }) => event.preventDefault());
    render(
      <form onSubmit={onSubmit}>
        <HeldButton type="submit" reason="Fill in every field">
          Save
        </HeldButton>
      </form>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(onSubmit).not.toHaveBeenCalled();
  });
});

describe("SpotTip", () => {
  it("keeps one button, and the focus on it, when another action takes the spot", () => {
    const draw = (name: string) => (
      <SpotTip label={name}>
        <button type="button" aria-label={name} />
      </SpotTip>
    );
    const view = render(draw("Stop"));
    const button = screen.getByRole("button", { name: "Stop" });
    act(() => button.focus());
    view.rerender(draw("Send"));
    expect(screen.getByRole("button", { name: "Send" })).toBe(button);
    expect(document.activeElement).toBe(button);
  });

  it("shows over a button that is disabled", async () => {
    vi.useFakeTimers();
    render(
      <SpotTip label="Choose a model first.">
        <button type="button" aria-label="Start" disabled />
      </SpotTip>,
    );
    const spot = screen.getByRole("button", { name: "Start" }).parentElement as HTMLElement;
    fireEvent.pointerEnter(spot, { pointerType: "mouse" });
    fireEvent.pointerMove(spot, { pointerType: "mouse" });
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByRole("tooltip", { hidden: true }).textContent).toBe("Choose a model first.");
  });
});
