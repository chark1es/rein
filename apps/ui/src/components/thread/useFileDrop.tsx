/**
 * Files dragged from the desktop onto a composer become attachments. The
 * thread composer and the new-thread draft share this (ADR-119), so both
 * accept a drop the same way and show the same overlay while one is over them.
 *
 * When targeting a WSL computer (ADR-179), Windows paths or `file://` URIs
 * carried by a drop (such as dragged folders or Explorer paths) are translated
 * into WSL Linux paths and shell-quoted when they contain spaces before
 * reaching the composer. Non-WSL hosts keep the exact native attachment
 * behaviour unchanged.
 */
import { type DragEvent, useState } from "react";
import { isWindowsPath, translateWindowsPathForWsl } from "@/features/wsl/wslPaths";

/** Converts a `file://` URI (including `file:///C:/...` and `file://wsl.localhost/...`) to an OS path. */
export function fileUriToPath(uri: string): string | null {
  const trimmed = uri.trim();
  if (!trimmed.toLowerCase().startsWith("file://")) return null;
  try {
    const parsed = new URL(trimmed);
    const decodedPath = decodeURIComponent(parsed.pathname);
    if (parsed.host && parsed.host.toLowerCase() !== "localhost") {
      return `\\\\${parsed.host}${decodedPath.replaceAll("/", "\\")}`;
    }
    // `file:///C:/Users/alice` -> `C:\Users\alice`
    if (/^\/[A-Za-z]:/.test(decodedPath)) {
      return decodedPath.slice(1).replaceAll("/", "\\");
    }
    return decodedPath;
  } catch {
    return null;
  }
}

/**
 * Formats a dropped path for insertion into a space-delimited prompt: paths
 * containing spaces or shell-ambiguous characters are single-quoted.
 */
export function formatDroppedPath(path: string): string {
  if (!/[\s'"`$\\&;|<>()*?[\]#~]/.test(path)) return path;
  return `'${path.replaceAll("'", "'\\''")}'`;
}

/**
 * Extracts file or folder paths carried by a drag-and-drop `DataTransfer`
 * (`text/uri-list` or plain Windows paths), translating Windows paths into
 * Linux paths when targeting a WSL distribution.
 */
export function extractDroppedPaths(
  dataTransfer: Partial<Pick<DataTransfer, "getData">> | null | undefined,
  wslDistro: string | null = null,
): string[] {
  if (!dataTransfer || typeof dataTransfer.getData !== "function") return [];
  const paths: string[] = [];
  const uriList = dataTransfer.getData("text/uri-list");
  if (uriList) {
    for (const line of uriList.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) continue;
      const converted = fileUriToPath(trimmed);
      if (converted) paths.push(converted);
    }
  }
  if (paths.length === 0) {
    const plain = dataTransfer.getData("text/plain")?.trim();
    if (plain) {
      const lines = plain
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter(Boolean);
      if (lines.length > 0 && lines.every(isWindowsPath)) {
        paths.push(...lines);
      }
    }
  }
  if (wslDistro) {
    return paths.map((path) => translateWindowsPathForWsl(path, wslDistro));
  }
  return paths;
}

/** Whether a drag carries files; text, links and app drags are left to the browser. */
function carriesFiles(event: DragEvent<HTMLElement>): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes("Files");
}

function carriesUriList(event: DragEvent<HTMLElement>): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes("text/uri-list");
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "TEXTAREA" || tag === "INPUT" || target.isContentEditable;
}

export type FileDropOptions = {
  /** Target WSL distribution name when dropping onto a WSL computer (ADR-179). */
  wslDistro?: string | null | undefined;
  /** Called with translated (and space-quoted) paths when a folder or path URI is dropped for WSL. */
  onDropPaths?: ((paths: string[]) => void) | undefined;
};

export function useFileDrop(
  enabled: boolean,
  addFiles: (files: File[]) => void,
  options: FileDropOptions = {},
) {
  const [dragging, setDragging] = useState(false);
  const wslDistro = options.wslDistro ?? null;
  const isWsl = Boolean(wslDistro);

  const handlers = {
    onDragEnter: (event: DragEvent<HTMLElement>) => {
      if (!enabled) return;
      if (carriesFiles(event)) {
        event.preventDefault();
        setDragging(true);
        return;
      }
      if (
        isWsl &&
        options.onDropPaths &&
        carriesUriList(event) &&
        !isEditableTarget(event.target)
      ) {
        event.preventDefault();
        setDragging(true);
      }
    },
    onDragOver: (event: DragEvent<HTMLElement>) => {
      if (!enabled) return;
      if (carriesFiles(event)) {
        event.preventDefault();
        event.dataTransfer.dropEffect = "copy";
        return;
      }
      // For WSL hosts, allow non-editable surfaces to accept URI drops while
      // leaving text/editable drags to the browser so ordinary textarea
      // editing is never interrupted.
      if (
        isWsl &&
        options.onDropPaths &&
        carriesUriList(event) &&
        !isEditableTarget(event.target)
      ) {
        event.preventDefault();
        event.dataTransfer.dropEffect = "copy";
      }
    },
    onDragLeave: (event: DragEvent<HTMLElement>) => {
      if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
      setDragging(false);
    },
    onDrop: (event: DragEvent<HTMLElement>) => {
      setDragging(false);
      if (!isWsl) {
        // Non-WSL hosts preserve the exact original file attachment behaviour:
        // 0-byte files (e.g. `.gitkeep`) still attach, and `text/uri-list` is
        // never typed into the composer.
        if (!carriesFiles(event)) return;
        // A file dropped here never opens in the window, even while attaching is off.
        event.preventDefault();
        if (!enabled) return;
        const files = Array.from(event.dataTransfer.files);
        if (files.length > 0) addFiles(files);
        return;
      }

      if (carriesFiles(event)) {
        event.preventDefault();
        if (!enabled) return;
        const files = Array.from(event.dataTransfer.files);
        const droppedPaths = extractDroppedPaths(event.dataTransfer, wslDistro);
        // Dropped folders appear as 0-byte typeless File entries in WebView2;
        // hand their translated Linux paths to `onDropPaths` when available.
        const attachable = files.filter((file) => file.size > 0 || file.type !== "");
        if (attachable.length > 0) {
          addFiles(attachable);
        } else if (droppedPaths.length > 0 && options.onDropPaths) {
          options.onDropPaths(droppedPaths.map(formatDroppedPath));
        } else if (files.length > 0) {
          addFiles(files);
        }
        return;
      }

      // Path-only drop for WSL (e.g. `text/uri-list` `file://` or a plain
      // Windows/UNC path dragged into the composer): only claim when the
      // payload actually parses as recognized paths so ordinary text and
      // `https://` link drops remain unaffected.
      if (!enabled || !options.onDropPaths) return;
      const droppedPaths = extractDroppedPaths(event.dataTransfer, wslDistro);
      if (droppedPaths.length === 0) return;
      event.preventDefault();
      options.onDropPaths(droppedPaths.map(formatDroppedPath));
    },
  };
  return { dragging, handlers };
}

/** Covers the composer while files are over it. */
export function FileDropOverlay({ label }: { label: string }) {
  return (
    <div
      style={{
        position: "absolute",
        inset: 0,
        zIndex: 10,
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        borderRadius: 12,
        background: "var(--bg-raised)",
      }}
    >
      <p className="q-badge you" style={{ height: 26, padding: "0 10px" }}>
        {label}
      </p>
    </div>
  );
}
