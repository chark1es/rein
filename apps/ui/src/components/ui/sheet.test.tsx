// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Sheet, SheetBody, SheetClose, SheetContent, SheetFooter, SheetTitle } from "./sheet";

afterEach(cleanup);

function Example({ onClosed, onApprove }: { onClosed: () => void; onApprove: () => void }) {
  return (
    <Sheet defaultOpen onOpenChangeComplete={(open) => (open ? undefined : onClosed())}>
      <SheetContent>
        <SheetTitle>Run npm test on studio</SheetTitle>
        <SheetBody>
          <p>npm test</p>
        </SheetBody>
        <SheetFooter>
          <SheetClose>Deny</SheetClose>
          <SheetClose action={onApprove}>Approve</SheetClose>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  );
}

describe("Sheet", () => {
  it("opens as a modal dialog named by its title", async () => {
    render(<Example onClosed={() => undefined} onApprove={() => undefined} />);
    const dialog = await screen.findByRole("dialog", { name: "Run npm test on studio" });
    expect(dialog.getAttribute("aria-modal")).toBe("true");
    expect(dialog.querySelector('[data-slot="sheet-grabber"]')).not.toBeNull();
  });

  it("gives its body a content-sized flex basis so WebKit doesn't collapse it", async () => {
    render(<Example onClosed={() => undefined} onApprove={() => undefined} />);
    await screen.findByRole("dialog", { name: "Run npm test on studio" });
    const body = screen.getByText("npm test").closest<HTMLElement>("[data-slot=sheet-body]");
    expect(body?.classList.contains("flex-auto")).toBe(true);
    expect(body?.classList.contains("flex-1")).toBe(false);
  });

  it("leaves its backdrop's fade to the drawer", async () => {
    render(<Example onClosed={() => undefined} onApprove={() => undefined} />);
    await screen.findByRole("dialog");
    const backdrop = document.querySelector('[data-slot="drawer-backdrop"]');
    expect(backdrop?.className).toBe("fixed inset-0 bg-scrim");
  });

  it("closes on Escape and reports it once the exit finishes", async () => {
    const onClosed = vi.fn();
    render(<Example onClosed={onClosed} onApprove={() => undefined} />);
    const dialog = await screen.findByRole("dialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(onClosed).toHaveBeenCalledTimes(1));
  });

  it("runs a Close part's action before it closes", async () => {
    const onClosed = vi.fn();
    const onApprove = vi.fn();
    render(<Example onClosed={onClosed} onApprove={onApprove} />);
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    await waitFor(() => expect(onClosed).toHaveBeenCalledTimes(1));
    expect(onApprove).toHaveBeenCalledTimes(1);
  });
});
