// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { LazyModalOverlay, LazyTransientOverlay } from "./lazyDialogs";
import { type LazyPane, lazyPane, pageReload } from "./lazyPanes";

function DemoDialog({ open, onRender }: { open: boolean; onRender: (open: boolean) => void }) {
  onRender(open);
  return <div data-testid="demo-dialog" data-open={String(open)} />;
}

function LoadedDialog({ open }: { open: boolean }) {
  return open ? <div data-testid="loaded-dialog">ready</div> : null;
}

function RecoveredDialog({ open }: { open: boolean }) {
  return open ? <div data-testid="recovered-dialog">recovered</div> : null;
}

function MediaViewer({ onClose }: { onClose: () => void }) {
  return (
    <div data-testid="viewer-loaded">
      <button type="button" onClick={onClose}>
        done
      </button>
    </div>
  );
}

function ToggleModalHost({
  pane,
  onRender,
}: {
  pane: LazyPane<{ open: boolean; onRender: (open: boolean) => void }>;
  onRender: (open: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen((value) => !value)}>
        toggle
      </button>
      <LazyModalOverlay
        pane={pane}
        props={{ open, onRender }}
        open={open}
        title="Demo"
        onClose={() => setOpen(false)}
      />
    </>
  );
}

function OpenModalHost({
  pane,
  title,
  withComposer = false,
}: {
  pane: LazyPane<{ open: boolean }>;
  title: string;
  withComposer?: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      {withComposer ? <textarea aria-label="Composer" /> : null}
      <button type="button" onClick={() => setOpen(true)}>
        open
      </button>
      <LazyModalOverlay
        pane={pane}
        props={{ open }}
        open={open}
        title={title}
        onClose={() => setOpen(false)}
      />
    </>
  );
}

type RealDialogProps = { open: boolean; onOpenChange: (open: boolean) => void };

/** A real ui-sdk dialog, so its own focus return runs as in the app. */
function RealDialog({ open, onOpenChange }: RealDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogTitle>Real</DialogTitle>
        <input aria-label="Field" />
      </DialogContent>
    </Dialog>
  );
}

/** Opens from the composer the way Ctrl+K does: focus stays on the composer. */
function RealModalHost({ pane }: { pane: LazyPane<RealDialogProps> }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <textarea aria-label="Composer" />
      <button type="button" tabIndex={-1} onClick={() => setOpen(true)}>
        open
      </button>
      <LazyModalOverlay
        pane={pane}
        props={{ open, onOpenChange: setOpen }}
        open={open}
        title="Palette"
        onClose={() => setOpen(false)}
      />
    </>
  );
}

function TransientOverlayHost({ pane }: { pane: LazyPane<{ onClose: () => void }> }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <textarea aria-label="Composer" />
      <button type="button" tabIndex={-1} onClick={() => setOpen(true)}>
        view
      </button>
      {open ? (
        <LazyTransientOverlay
          pane={pane}
          props={{ onClose: () => setOpen(false) }}
          title="Image"
          onClose={() => setOpen(false)}
        />
      ) : null}
    </>
  );
}

/** An overlay that throws while drawing until `fragile.broken` is false. */
const fragile = { broken: true };
function Fragile({ onClose }: { onClose: () => void }) {
  if (fragile.broken) throw new Error("bad data");
  return (
    <button type="button" data-testid="fragile-ok" onClick={onClose}>
      ok
    </button>
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("LazyModalOverlay", () => {
  it("latches mounted on first open and stays mounted across close to preserve exit animations", async () => {
    const mountCount = vi.fn();
    const states: boolean[] = [];

    const pane = lazyPane<{ open: boolean; onRender: (open: boolean) => void }>(async () => {
      mountCount();
      return DemoDialog;
    });

    render(<ToggleModalHost pane={pane} onRender={(value) => states.push(value)} />);
    // Never loaded while closed.
    expect(mountCount).not.toHaveBeenCalled();
    expect(screen.queryByTestId("demo-dialog")).toBeNull();

    // First open loads and mounts.
    fireEvent.click(screen.getByRole("button", { name: "toggle" }));
    const dialog = await screen.findByTestId("demo-dialog");
    expect(dialog.getAttribute("data-open")).toBe("true");
    expect(mountCount).toHaveBeenCalledTimes(1);

    // Closing keeps the dialog mounted with open=false so exit transitions run.
    fireEvent.click(screen.getByRole("button", { name: "toggle" }));
    expect(screen.getByTestId("demo-dialog").getAttribute("data-open")).toBe("false");
    expect(states).toContain(false);
  });

  it("shows a focus-owning, dismissible pending modal while the import is delayed", async () => {
    let resolveImport!: () => void;
    const pane = lazyPane<{ open: boolean }>(
      () =>
        new Promise((resolve) => {
          resolveImport = () => resolve(LoadedDialog);
        }),
    );

    render(<OpenModalHost pane={pane} title="Command palette" withComposer />);
    const composer = screen.getByLabelText("Composer");
    composer.focus();
    expect(document.activeElement).toBe(composer);

    // Open while chunk is still pending: focus moves off the composer into the pending dialog.
    fireEvent.click(screen.getByRole("button", { name: "open" }));
    const pending = screen.getByRole("dialog", { name: "Command palette" });
    expect(pending).toBeTruthy();
    expect(document.activeElement).not.toBe(composer);
    expect(pending.contains(document.activeElement)).toBe(true);

    // Escape dismisses the pending modal and returns focus to the composer.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(composer);

    // Reopen and finish the import.
    fireEvent.click(screen.getByRole("button", { name: "open" }));
    expect(screen.getByRole("dialog", { name: "Command palette" })).toBeTruthy();
    await act(async () => {
      resolveImport();
    });
    expect(await screen.findByTestId("loaded-dialog")).toBeTruthy();
  });

  it("shows Retry and Close on failure, and recovers on reopen without caching a rejected import", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    vi.spyOn(pageReload, "run").mockImplementation(() => undefined);
    let fail = true;
    const pane = lazyPane<{ open: boolean }>(async () => {
      if (fail) throw new Error("offline");
      return RecoveredDialog;
    });

    render(<OpenModalHost pane={pane} title="Shortcuts" />);
    fireEvent.click(screen.getByRole("button", { name: "open" }));

    // Error state shows Retry and Close inside an accessible dialog.
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("This screen didn't load");
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    const closeButtons = screen.getAllByRole("button", { name: "Close" });
    expect(closeButtons.length).toBeGreaterThan(0);

    // Close dismisses the error and resets the rejected lazy import.
    fireEvent.click(closeButtons[closeButtons.length - 1] as HTMLElement);
    expect(screen.queryByRole("dialog")).toBeNull();

    // Network returns; reopening succeeds with a fresh import.
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "open" }));
    expect(await screen.findByTestId("recovered-dialog")).toBeTruthy();
  });
});

describe("focus across a lazy modal's whole life", () => {
  function openFromComposer() {
    const composer = screen.getByLabelText("Composer");
    composer.focus();
    fireEvent.click(screen.getByRole("button", { name: "open" }));
    return composer;
  }

  it("returns focus to the opener after the pending frame gives way to the real dialog", async () => {
    let resolveImport!: () => void;
    const pane = lazyPane<RealDialogProps>(
      () =>
        new Promise((resolve) => {
          resolveImport = () => resolve(RealDialog);
        }),
    );
    render(<RealModalHost pane={pane} />);
    const composer = openFromComposer();
    const pending = screen.getByRole("dialog", { name: "Palette" });
    expect(pending.contains(document.activeElement)).toBe(true);

    await act(async () => resolveImport());
    const field = await screen.findByLabelText("Field");
    const real = field.closest('[role="dialog"]') as HTMLElement;
    await waitFor(() => expect(real.contains(document.activeElement)).toBe(true));

    await act(async () => {
      fireEvent.keyDown(document.activeElement as HTMLElement, { key: "Escape" });
    });
    await waitFor(() => expect(document.activeElement).toBe(composer));
  });

  it("returns focus to the opener when the error footer's Close dismisses a failed load", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const pane = lazyPane<RealDialogProps>(async () => {
      throw new Error("offline");
    });
    render(<RealModalHost pane={pane} />);
    const composer = openFromComposer();
    const alert = await screen.findByRole("alert");
    fireEvent.click(within(alert).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    // The frame gives focus back as it closes, which can be a moment later.
    await waitFor(() => expect(document.activeElement).toBe(composer));
  });

  it("returns focus to the opener after Retry brings in the real dialog", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    vi.spyOn(pageReload, "run").mockImplementation(() => undefined);
    let fail = true;
    const pane = lazyPane<RealDialogProps>(async () => {
      if (fail) throw new Error("offline");
      return RealDialog;
    });
    render(<RealModalHost pane={pane} />);
    const composer = openFromComposer();
    await screen.findByRole("alert");
    fail = false;
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    });
    const field = await screen.findByLabelText("Field");
    const real = field.closest('[role="dialog"]') as HTMLElement;
    await waitFor(() => expect(real.contains(document.activeElement)).toBe(true));

    await act(async () => {
      fireEvent.keyDown(document.activeElement as HTMLElement, { key: "Escape" });
    });
    await waitFor(() => expect(document.activeElement).toBe(composer));
  });
});

describe("LazyTransientOverlay (used by LazyMedia and phone sheets)", () => {
  it("returns focus to the opener when the overlay that loaded behind a pending frame closes", async () => {
    let resolveImport!: () => void;
    const pane = lazyPane<{ onClose: () => void }>(
      () =>
        new Promise((resolve) => {
          resolveImport = () => resolve(MediaViewer);
        }),
    );
    render(<TransientOverlayHost pane={pane} />);
    const composer = screen.getByLabelText("Composer");
    composer.focus();
    fireEvent.click(screen.getByRole("button", { name: "view" }));
    expect(screen.getByRole("dialog", { name: "Image" }).contains(document.activeElement)).toBe(
      true,
    );
    await act(async () => resolveImport());
    const done = await screen.findByRole("button", { name: "done" });
    done.focus();
    fireEvent.click(done);
    await waitFor(() => expect(document.activeElement).toBe(composer));
  });

  it("handles delayed load and recovers after failure + close + reopen", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    vi.spyOn(pageReload, "run").mockImplementation(() => undefined);
    let fail = true;
    const pane = lazyPane<{ onClose: () => void }>(async () => {
      if (fail) throw new Error("network error");
      return MediaViewer;
    });

    render(<TransientOverlayHost pane={pane} />);
    fireEvent.click(screen.getByRole("button", { name: "view" }));
    await screen.findByRole("alert");
    const closeButtons = screen.getAllByRole("button", { name: "Close" });
    fireEvent.click(closeButtons[closeButtons.length - 1] as HTMLElement);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "view" }));
    expect(await screen.findByTestId("viewer-loaded")).toBeTruthy();
  });
  it("shows its plain body when the loaded overlay fails to draw, and Retry draws it again", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    fragile.broken = true;
    const pane = lazyPane<{ onClose: () => void }>(async () => Fragile);
    const { resetRenderHealthForTests, renderCrashCount } = await import("@/lib/renderHealth");
    resetRenderHealthForTests();
    render(
      <LazyTransientOverlay
        pane={pane}
        props={{ onClose: () => {} }}
        title="Approval"
        onClose={() => {}}
        fallbackBody={(retry) => (
          <button type="button" onClick={retry}>
            plain retry
          </button>
        )}
      />,
    );
    const plain = await screen.findByRole("button", { name: "plain retry" });
    // Still inside the dialog frame, and counted for the phone's OTA check.
    expect(screen.getByRole("dialog", { name: "Approval" }).contains(plain)).toBe(true);
    expect(renderCrashCount()).toBe(1);
    fragile.broken = false;
    fireEvent.click(plain);
    expect(await screen.findByTestId("fragile-ok")).toBeTruthy();
  });
});
