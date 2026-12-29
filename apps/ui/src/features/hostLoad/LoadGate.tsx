/**
 * Where the load notice goes (ADR-140), without loading it at startup.
 *
 * The gates ask the store one question: does any connected computer warn?
 * Only then is `LoadNotice.tsx` (its words, its hide logic, its styles)
 * fetched. A notice whose code does not arrive shows nothing: the sidebar
 * and the inbox keep working, and the next warning tries again.
 */

import { Component, lazy, type ReactNode, Suspense } from "react";

import { useAnyHostLoad } from "./hostLoadStore";

const SidebarLoadNotice = lazy(() =>
  import("./LoadNotice").then((module) => ({ default: module.SidebarLoadNotice })),
);
const PhoneLoadIcon = lazy(() =>
  import("./LoadNotice").then((module) => ({ default: module.PhoneLoadIcon })),
);

/** Renders nothing in place of a notice that failed to load or draw. */
class Quiet extends Component<{ children: ReactNode }, { failed: boolean }> {
  override state = { failed: false };

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }

  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

function Gate({ children }: { children: ReactNode }) {
  const warns = useAnyHostLoad();
  if (!warns) return null;
  return (
    <Quiet>
      <Suspense fallback={null}>{children}</Suspense>
    </Quiet>
  );
}

/** The sidebar's place for the notice. */
export function SidebarLoadGate() {
  return (
    <Gate>
      <SidebarLoadNotice />
    </Gate>
  );
}

/** The phone inbox's place for the load icon. */
export function PhoneLoadGate() {
  return (
    <Gate>
      <PhoneLoadIcon />
    </Gate>
  );
}
