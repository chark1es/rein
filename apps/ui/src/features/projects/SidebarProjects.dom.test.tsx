// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";

import { RenameField } from "./SidebarProjects";

afterEach(cleanup);

function renderField() {
  const onDone = vi.fn();
  render(<RenameField initial="site" onDone={onDone} />);
  const input = screen.getByRole("textbox") as HTMLInputElement;
  fireEvent.change(input, { target: { value: "ウェブサイト" } });
  return { input, onDone };
}

describe("a project's name in the sidebar", () => {
  it("is saved by Enter, but not by the Enter that confirms an IME's conversion", () => {
    const { input, onDone } = renderField();
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    fireEvent.keyDown(input, { key: "Enter", isComposing: false, keyCode: 229 });
    expect(onDone).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onDone).toHaveBeenCalledExactlyOnceWith("ウェブサイト");
  });

  it("is given up by Esc, but not by the Esc that drops a conversion", () => {
    const { input, onDone } = renderField();
    fireEvent.keyDown(input, { key: "Escape", isComposing: true });
    expect(onDone).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onDone).toHaveBeenCalledExactlyOnceWith(null);
  });
});
