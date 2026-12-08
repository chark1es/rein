/**
 * Files dragged from the desktop onto a composer become attachments. The
 * thread composer and the new-thread draft share this (ADR-111), so both
 * accept a drop the same way and show the same overlay while one is over them.
 */
import { type DragEvent, useState } from "react";

/** Whether a drag carries files; text, links and app drags are left to the browser. */
function carriesFiles(event: DragEvent<HTMLElement>): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes("Files");
}

export function useFileDrop(enabled: boolean, addFiles: (files: File[]) => void) {
  const [dragging, setDragging] = useState(false);
  const handlers = {
    onDragEnter: (event: DragEvent<HTMLElement>) => {
      if (!enabled || !carriesFiles(event)) return;
      event.preventDefault();
      setDragging(true);
    },
    onDragOver: (event: DragEvent<HTMLElement>) => {
      // Only a file drag is taken here: claiming text would stop the textarea
      // from receiving dragged text and swallow it on drop.
      if (!enabled || !carriesFiles(event)) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "copy";
    },
    onDragLeave: (event: DragEvent<HTMLElement>) => {
      if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
      setDragging(false);
    },
    onDrop: (event: DragEvent<HTMLElement>) => {
      setDragging(false);
      if (!carriesFiles(event)) return;
      // A file dropped here never opens in the window, even while attaching is off.
      event.preventDefault();
      if (!enabled) return;
      const files = Array.from(event.dataTransfer.files);
      if (files.length > 0) addFiles(files);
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
