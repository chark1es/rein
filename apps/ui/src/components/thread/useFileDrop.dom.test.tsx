// @vitest-environment jsdom
import { cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { extractDroppedPaths, fileUriToPath, formatDroppedPath, useFileDrop } from "./useFileDrop";

function Target({
  addFiles,
  wslDistro = null,
  onDropPaths,
  acceptsFiles,
  onRefused,
}: {
  addFiles: (files: File[]) => void;
  wslDistro?: string | null;
  onDropPaths?: (paths: string[]) => void;
  acceptsFiles?: boolean;
  onRefused?: () => void;
}) {
  const drop = useFileDrop(true, addFiles, { wslDistro, onDropPaths, acceptsFiles, onRefused });
  return (
    <div data-testid="target" {...drop.handlers}>
      <textarea data-testid="editor" />
      {drop.dragging ? "dragging" : "idle"}
    </div>
  );
}

/** Fires a drag event and says whether the handler claimed it. */
function claimed(
  kind: "dragEnter" | "dragOver" | "drop",
  element: HTMLElement,
  dataTransfer: {
    types: string[];
    files: File[];
    getData?: (type: string) => string;
  },
): boolean {
  const event = createEvent[kind](element, {
    dataTransfer: {
      getData: () => "",
      ...dataTransfer,
      dropEffect: "none",
    },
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
    expect(target.textContent).toContain("dragging");
    expect(claimed("dragOver", target, files)).toBe(true);
    expect(claimed("drop", target, files)).toBe(true);
    expect(addFiles).toHaveBeenCalledWith([file]);
  });

  it("claims a file it can't attach and says so, without inviting the drop", () => {
    const addFiles = vi.fn();
    const onRefused = vi.fn();
    render(<Target addFiles={addFiles} acceptsFiles={false} onRefused={onRefused} />);
    const target = screen.getByTestId("target");
    const files = { types: ["Files"], files: [new File(["x"], "a.txt")] };
    expect(claimed("dragEnter", target, files)).toBe(true);
    expect(target.textContent).toContain("idle");
    // Claimed, or the browser would open the file in the window.
    expect(claimed("dragOver", target, files)).toBe(true);
    expect(claimed("drop", target, files)).toBe(true);
    expect(addFiles).not.toHaveBeenCalled();
    expect(onRefused).toHaveBeenCalledTimes(1);
  });

  it("still takes a WSL path as text while files can't be attached", () => {
    const onDropPaths = vi.fn();
    const onRefused = vi.fn();
    render(
      <Target
        addFiles={vi.fn()}
        wslDistro="Debian"
        onDropPaths={onDropPaths}
        acceptsFiles={false}
        onRefused={onRefused}
      />,
    );
    const folder = {
      types: ["text/uri-list"],
      files: [],
      getData: (type: string) => (type === "text/uri-list" ? "file:///C:/work/paths-only" : ""),
    };
    expect(claimed("drop", screen.getByTestId("target"), folder)).toBe(true);
    expect(onDropPaths).toHaveBeenCalledWith(["/mnt/c/work/paths-only"]);
    expect(onRefused).not.toHaveBeenCalled();
  });

  it("leaves a text or link drag to the browser, so the textarea still takes it", () => {
    const addFiles = vi.fn();
    render(<Target addFiles={addFiles} />);
    const target = screen.getByTestId("target");
    const text = { types: ["text/plain", "text/uri-list"], files: [] };
    expect(claimed("dragEnter", target, text)).toBe(false);
    expect(claimed("dragOver", target, text)).toBe(false);
    expect(claimed("drop", target, text)).toBe(false);
    expect(target.textContent).toContain("idle");
    expect(addFiles).not.toHaveBeenCalled();
  });

  it("preserves non-WSL behaviour for 0-byte typeless files and never types uri-list paths", () => {
    const addFiles = vi.fn();
    const onDropPaths = vi.fn();
    render(<Target addFiles={addFiles} onDropPaths={onDropPaths} />);
    const target = screen.getByTestId("target");
    const gitkeep = new File([], ".gitkeep", { type: "" });
    const payload = {
      types: ["Files", "text/uri-list"],
      files: [gitkeep],
      getData: (type: string) => (type === "text/uri-list" ? "file:///tmp/.gitkeep" : ""),
    };
    expect(claimed("drop", target, payload)).toBe(true);
    expect(addFiles).toHaveBeenCalledWith([gitkeep]);
    expect(onDropPaths).not.toHaveBeenCalled();
  });

  it("quotes dropped paths with spaces and shell metacharacters", () => {
    expect(formatDroppedPath("/mnt/c/Users/alice/repo")).toBe("/mnt/c/Users/alice/repo");
    expect(formatDroppedPath("/mnt/c/My Projects/日本語")).toBe("'/mnt/c/My Projects/日本語'");
    expect(formatDroppedPath("/home/alice/it's here")).toBe("'/home/alice/it'\\''s here'");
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

  it("accepts path-only drops (UNC, spaces, Unicode) on WSL hosts and quotes spaces", () => {
    const addFiles = vi.fn();
    const onDropPaths = vi.fn();
    render(<Target addFiles={addFiles} wslDistro="Debian" onDropPaths={onDropPaths} />);
    const target = screen.getByTestId("target");

    // 1. text/uri-list without Files type (UNC + spaces + Unicode)
    const uriDrop = {
      types: ["text/uri-list"],
      files: [],
      getData: (type: string) =>
        type === "text/uri-list"
          ? [
              "file:///C:/My%20Projects/%E6%97%A5%E6%9C%AC%E8%AA%9E",
              "file://wsl.localhost/Debian/home/alice/my%20app",
            ].join("\r\n")
          : "",
    };
    expect(claimed("dragOver", target, uriDrop)).toBe(true);
    expect(claimed("drop", target, uriDrop)).toBe(true);
    expect(onDropPaths).toHaveBeenLastCalledWith([
      "'/mnt/c/My Projects/日本語'",
      "'/home/alice/my app'",
    ]);

    // 2. text/plain Windows & UNC paths without Files type
    const plainPathDrop = {
      types: ["text/plain"],
      files: [],
      getData: (type: string) =>
        type === "text/plain"
          ? "\\\\wsl$\\Debian\\home\\alice\\プロジェクト\nC:\\Users\\alice\\My Repo"
          : "",
    };
    expect(claimed("dragOver", target, plainPathDrop)).toBe(false);
    expect(claimed("drop", target, plainPathDrop)).toBe(true);
    expect(onDropPaths).toHaveBeenLastCalledWith([
      "/home/alice/プロジェクト",
      "'/mnt/c/Users/alice/My Repo'",
    ]);
    expect(addFiles).not.toHaveBeenCalled();
  });

  it("does not interfere with ordinary text or https link editing in a WSL composer textarea", () => {
    const addFiles = vi.fn();
    const onDropPaths = vi.fn();
    render(<Target addFiles={addFiles} wslDistro="Debian" onDropPaths={onDropPaths} />);
    const editor = screen.getByTestId("editor");

    const plainText = {
      types: ["text/plain"],
      files: [],
      getData: (type: string) => (type === "text/plain" ? "just some prose" : ""),
    };
    expect(claimed("dragEnter", editor, plainText)).toBe(false);
    expect(claimed("dragOver", editor, plainText)).toBe(false);
    expect(claimed("drop", editor, plainText)).toBe(false);

    const webLink = {
      types: ["text/uri-list", "text/plain"],
      files: [],
      getData: (type: string) =>
        type === "text/uri-list" ? "https://example.com/docs" : "https://example.com/docs",
    };
    expect(claimed("dragOver", editor, webLink)).toBe(false);
    expect(claimed("drop", editor, webLink)).toBe(false);
    expect(onDropPaths).not.toHaveBeenCalled();
  });
});
