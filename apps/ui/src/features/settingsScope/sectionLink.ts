import { createContext, useContext, useEffect } from "react";

/** Whether the computer this part of a Settings page belongs to is online now. */
export const SectionOnline = createContext(true);

/**
 * Runs `read` when the section opens and again whenever its computer comes
 * back: a section stays mounted through a drop (ADR-297), so nothing else
 * would read what changed meanwhile. `read` must be stable.
 */
export function useReadWhileOnline(read: () => unknown): void {
  const online = useContext(SectionOnline);
  useEffect(() => {
    if (online) void read();
  }, [online, read]);
}
