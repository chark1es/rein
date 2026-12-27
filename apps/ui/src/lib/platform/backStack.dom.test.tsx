// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { AlertDialog, AlertDialogContent, AlertDialogTitle } from "@/components/ui/alert-dialog";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { Sheet, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { installPopupStubs } from "@/test/popups";
import { pushBackLayer, useBackLayer } from "./backStack";
import { bootBackButton } from "./goBack";

beforeAll(() => {
  installPopupStubs();
  bootBackButton();
});
afterEach(cleanup);

/** What `MainActivity` runs. */
function back(): boolean {
  let handled = false;
  act(() => {
    handled = (window as unknown as { __reinBack: () => boolean }).__reinBack();
  });
  return handled;
}

function Overlays({ refuse = false }: { refuse?: boolean }) {
  const [sheet, setSheet] = useState(true);
  const [dialog, setDialog] = useState(true);
  return (
    <>
      <output aria-label="sheet">{String(sheet)}</output>
      <output aria-label="dialog">{String(dialog)}</output>
      <Sheet open={sheet} onOpenChange={setSheet}>
        <SheetContent>
          <SheetTitle>Changes</SheetTitle>
          <Dialog open={dialog} onOpenChange={(open) => (refuse ? undefined : setDialog(open))}>
            <DialogContent>
              <DialogTitle>Discard?</DialogTitle>
            </DialogContent>
          </Dialog>
        </SheetContent>
      </Sheet>
    </>
  );
}

const closed: string[] = [];

function Layer({ name, open }: { name: string; open: boolean }) {
  useBackLayer(open, () => closed.push(name));
  return null;
}

const shown = (name: string) => screen.getByLabelText(name).textContent;

describe("Android's Back", () => {
  it("is left to the shell on the inbox with nothing open", () => {
    const escaped = vi.fn();
    window.addEventListener("keydown", escaped);
    expect(back()).toBe(false);
    // The page's own Escape shortcuts are not Back.
    expect(escaped).not.toHaveBeenCalled();
    window.removeEventListener("keydown", escaped);
  });

  it("closes a dialog over a sheet, then the sheet, then nothing", async () => {
    render(<Overlays />);
    await screen.findByText("Discard?");
    expect(back()).toBe(true);
    await waitFor(() => expect(shown("dialog")).toBe("false"));
    expect(shown("sheet")).toBe("true");
    expect(back()).toBe(true);
    await waitFor(() => expect(shown("sheet")).toBe("false"));
    await waitFor(() => expect(back()).toBe(false));
  });

  it("is taken by a dialog that refuses to close", async () => {
    render(<Overlays refuse />);
    await screen.findByText("Discard?");
    expect(back()).toBe(true);
    expect(shown("dialog")).toBe("true");
    expect(shown("sheet")).toBe("true");
  });

  it("closes a menu, which keeps its own open state", async () => {
    render(
      <Menu defaultOpen>
        <MenuTrigger>Open</MenuTrigger>
        <MenuContent aria-label="Actions">
          <MenuItem>Rename</MenuItem>
        </MenuContent>
      </Menu>,
    );
    await screen.findByRole("menu");
    expect(back()).toBe(true);
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
  });

  it("closes an alert dialog", async () => {
    const change = vi.fn();
    render(
      <AlertDialog defaultOpen onOpenChange={change}>
        <AlertDialogContent>
          <AlertDialogTitle>Delete?</AlertDialogTitle>
        </AlertDialogContent>
      </AlertDialog>,
    );
    await screen.findByText("Delete?");
    expect(back()).toBe(true);
    expect(change.mock.calls[0]?.[0]).toBe(false);
  });

  it("closes registered layers newest first, and forgets closed ones", () => {
    closed.length = 0;
    const view = render(
      <>
        <Layer name="draft" open />
        <Layer name="terminal" open />
      </>,
    );
    expect(back()).toBe(true);
    expect(closed).toEqual(["terminal"]);
    view.rerender(
      <>
        <Layer name="draft" open />
        <Layer name="terminal" open={false} />
      </>,
    );
    expect(back()).toBe(true);
    expect(closed).toEqual(["terminal", "draft"]);
    view.unmount();
    expect(back()).toBe(false);
  });

  it("hands out one removal per layer", () => {
    const close = vi.fn();
    const off = pushBackLayer(close);
    off();
    off();
    expect(back()).toBe(false);
    expect(close).not.toHaveBeenCalled();
  });
});
