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
import { type DragEvent, useEffect, useId, useRef, useState } from "react";
import { composerDrops, duplicateDrop, registerNativeDropTarget } from "@/features/wsl/nativeDrop";
import { isWindowsPath, translateWindowsPathForWsl } from "@/features/wsl/wslPaths";
import { wslShell } from "@/lib/platform/wslShell";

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

function carriesPlainText(event: DragEvent<HTMLElement>): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes("text/plain");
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
  /**
   * Whether files can be attached; `enabled` unless given. Dropped WSL paths
   * are text, so they need only `enabled`.
   */
  acceptsFiles?: boolean | undefined;
  /**
   * Called when files are dropped that cannot be attached, to say why. With
   * it, such a drag is claimed, so the drop arrives here instead of opening
   * the file in the window.
   */
  onRefused?: (() => void) | undefined;
};

export function useFileDrop(
  enabled: boolean,
  addFiles: (files: File[]) => void,
  options: FileDropOptions = {},
) {
  const [dragging, setDragging] = useState(false);
  const wslDistro = options.wslDistro ?? null;
  const isWsl = Boolean(wslDistro);
  const takesFiles = enabled && (options.acceptsFiles ?? true);
  const claimsFiles = takesFiles || options.onRefused !== undefined;

  /** Attaches dropped files, or says why not. */
  const receiveFiles = (files: File[]) => {
    if (takesFiles) addFiles(files);
    else options.onRefused?.();
  };
  const receiveFilesRef = useRef(receiveFiles);
  receiveFilesRef.current = receiveFiles;
  const onDropPathsRef = useRef(options.onDropPaths);
  onDropPathsRef.current = options.onDropPaths;
  const dropId = useId();
  const acceptsPaths = Boolean(options.onDropPaths);
  const pending = useRef<ReturnType<typeof composerDrops> | null>(null);
  useEffect(() => {
    if (!enabled || !wslDistro || !acceptsPaths || !wslShell()?.onNativeDrop) return;
    const drops = composerDrops(
      (paths) =>
        onDropPathsRef.current?.(
          paths.map((path) => formatDroppedPath(translateWindowsPathForWsl(path, wslDistro))),
        ),
      (files) => receiveFilesRef.current(files),
    );
    pending.current = drops;
    const stop = registerNativeDropTarget(dropId, (entries) => {
      if (
        !duplicateDrop(
          dropId,
          entries.map((entry) => entry.path),
          true,
        )
      )
        drops.native(entries);
    });
    return () => {
      stop();
      drops.dispose();
      pending.current = null;
    };
  }, [dropId, enabled, wslDistro, acceptsPaths]);

  const handlers = {
    "data-wsl-drop": isWsl && enabled && acceptsPaths ? dropId : undefined,
    onDragEnter: (event: DragEvent<HTMLElement>) => {
      if (carriesFiles(event)) {
        if (!claimsFiles) return;
        event.preventDefault();
        // The overlay invites a drop: only where it would attach.
        if (takesFiles) setDragging(true);
        return;
      }
      if (!enabled) return;
      if (
        isWsl &&
        options.onDropPaths &&
        carriesUriList(event) &&
        (!isEditableTarget(event.target) || !carriesPlainText(event))
      ) {
        event.preventDefault();
        setDragging(true);
      }
    },
    onDragOver: (event: DragEvent<HTMLElement>) => {
      if (carriesFiles(event)) {
        if (!claimsFiles) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "copy";
        return;
      }
      if (!enabled) return;
      // For WSL hosts, claim URI-only drags even over the composer textarea
      // (so Chromium/WebView2 always delivers `drop` for `file://` URIs while
      // leaving `text/plain` + `text/uri-list` web-link/prose drags natively
      // accepted by the textarea and inspected on `drop`).
      if (
        isWsl &&
        options.onDropPaths &&
        carriesUriList(event) &&
        (!isEditableTarget(event.target) || !carriesPlainText(event))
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
        const files = Array.from(event.dataTransfer.files);
        if (files.length > 0) receiveFiles(files);
        return;
      }

      if (carriesFiles(event)) {
        event.preventDefault();
        if (!enabled) {
          options.onRefused?.();
          return;
        }
        const files = Array.from(event.dataTransfer.files);
        const droppedPaths = extractDroppedPaths(event.dataTransfer, wslDistro);
        const attached = files.filter((file) => file.size || file.type);
        if (!attached.length && droppedPaths.length && options.onDropPaths) {
          if (!duplicateDrop(dropId, droppedPaths))
            options.onDropPaths(droppedPaths.map(formatDroppedPath));
        } else if (files.length) {
          if (pending.current) pending.current.files(files);
          else receiveFiles(files);
        }
        return;
      }

      // Path-only drop for WSL (e.g. `text/uri-list` `file://` or a plain
      // Windows/UNC path dragged onto either composer chrome or the textarea):
      // only claim when the payload actually parses as recognized paths so
      // ordinary text and `https://` link drops remain unaffected.
      if (!enabled || !options.onDropPaths) return;
      const droppedPaths = extractDroppedPaths(event.dataTransfer, wslDistro);
      if (droppedPaths.length === 0) return;
      event.preventDefault();
      if (duplicateDrop(dropId, droppedPaths)) return;
      const paths = droppedPaths.map(formatDroppedPath);
      const editor = event.target;
      if (
        editor instanceof HTMLTextAreaElement &&
        editor.value &&
        !editor.readOnly &&
        !editor.disabled
      ) {
        editor.setRangeText(paths.join(" "), editor.selectionStart, editor.selectionEnd, "end");
        editor.dispatchEvent(new Event("input", { bubbles: true }));
      } else options.onDropPaths(paths);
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
