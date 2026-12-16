// @vitest-environment jsdom
import { cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { extractDroppedPaths, fileUriToPath, useFileDrop } from "./useFileDrop";

function Target({ addFiles }: { addFiles: (files: File[]) => void }) {
  const drop = useFileDrop(true, addFiles);
  return (
    <div data-testid="target" {...drop.handlers}>
      {drop.dragging ? "dragging" : "idle"}
    </div>
  );
}

/** Fires a drag event and says whether the handler claimed it. */
function claimed(
  kind: "dragEnter" | "dragOver" | "drop",
  element: HTMLElement,
  dataTransfer: { types: string[]; files: File[] },
): boolean {
  const event = createEvent[kind](element, {
    dataTransfer: { ...dataTransfer, dropEffect: "none" },
  });
  fireEvent(element, event);
  return event.defaultPrevented;
}

describe("useFileDrop", () => {
  afterEach(cleanup);

  it("takes a file drag and attaches the files", () => {
    const addFiles = vi.fn();
    render(<Target addFiles={addFiles} />);
    const target = screen.getByTestId("target");
    const file = new File(["x"], "a.txt", { type: "text/plain" });
    const files = { types: ["Files"], files: [file] };
    expect(claimed("dragEnter", target, files)).toBe(true);
    expect(target.textContent).toBe("dragging");
    expect(claimed("dragOver", target, files)).toBe(true);
    expect(claimed("drop", target, files)).toBe(true);
    expect(addFiles).toHaveBeenCalledWith([file]);
  });

  it("leaves a text or link drag to the browser, so the textarea still takes it", () => {
    const addFiles = vi.fn();
    render(<Target addFiles={addFiles} />);
    const target = screen.getByTestId("target");
    const text = { types: ["text/plain", "text/uri-list"], files: [] };
    expect(claimed("dragEnter", target, text)).toBe(false);
    expect(claimed("dragOver", target, text)).toBe(false);
    expect(claimed("drop", target, text)).toBe(false);
    expect(target.textContent).toBe("idle");
    expect(addFiles).not.toHaveBeenCalled();
  });

  it("translates dropped Windows file URIs and folders when targeting a WSL computer", () => {
    expect(fileUriToPath("file:///C:/Users/alice/my%20repo")).toBe("C:\\Users\\alice\\my repo");
    expect(fileUriToPath("file://wsl.localhost/Debian/home/alice/app")).toBe(
      "\\\\wsl.localhost\\Debian\\home\\alice\\app",
    );
    const paths = extractDroppedPaths(
      {
        getData: (type: string) =>
          type === "text/uri-list"
            ? "file:///C:/Users/alice/repo\r\nfile://wsl.localhost/Debian/home/alice/notes"
            : "",
      },
      "Debian",
    );
    expect(paths).toEqual(["/mnt/c/Users/alice/repo", "/home/alice/notes"]);
  });
});
