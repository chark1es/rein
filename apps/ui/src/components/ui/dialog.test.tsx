// @vitest-environment jsdom

import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createRef, type ReactNode, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import "@/lib/i18n";
import { stubPhoneLayout, stubPopupApis } from "@/test/popups";
import { Button } from "./button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "./dialog";

beforeEach(() => {
  stubPopupApis();
  stubPhoneLayout(false);
});

afterEach(cleanup);

function Example({ onSave = () => undefined }: { onSave?: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger>Rename</DialogTrigger>
      <DialogContent size="sm">
        <DialogHeader>
          <DialogTitle>Rename thread</DialogTitle>
          <DialogDescription>Shown in the sidebar.</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <input aria-label="Title" defaultValue="Fix the build" />
        </DialogBody>
        <DialogFooter>
          <Button variant="secondary" onClick={() => setOpen(false)}>
            Cancel
          </Button>
          <Button
            onClick={() => {
              onSave();
              setOpen(false);
            }}
          >
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

describe("Dialog", () => {
  it("is held by its top edge, so filling in never moves its title (ADR-299)", async () => {
    render(<Example />);
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    const classes = dialog.className.split(/\s+/);
    expect(classes).toContain("top-(--dialog-top)");
    expect(classes).toContain("bottom-auto");
    // Neither centres it again.
    expect(classes).not.toContain("m-auto");
    expect(classes).not.toContain("inset-0");
  });

  it("starts on Cancel, or on the dialog, never on a button that does the thing", async () => {
    const dialogWith = (footer: ReactNode) => (
      <Dialog open>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Sharing</DialogTitle>
          </DialogHeader>
          <DialogFooter>{footer}</DialogFooter>
        </DialogContent>
      </Dialog>
    );
    render(dialogWith(<Button variant="destructive">Stop sharing</Button>));
    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    expect(document.activeElement?.closest("button")).toBeNull();
    cleanup();

    render(
      dialogWith(
        <>
          <Button variant="ghost">Cancel</Button>
          <Button>Share</Button>
        </>,
      ),
    );
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Cancel" })),
    );
  });

  it("moves back to Cancel when the question changes under the confirm button", async () => {
    const ask = (title: string) => (
      <ConfirmDialog
        open
        title={title}
        description="Its turns pause."
        confirmLabel="Restart"
        onOpenChange={() => undefined}
        onConfirm={() => undefined}
      />
    );
    const view = render(ask("Restart atlas?"));
    const confirm = await screen.findByRole("button", { name: "Restart" });
    act(() => confirm.focus());
    view.rerender(ask("Restart atlas?"));
    expect(document.activeElement).toBe(confirm);
    view.rerender(ask("Restart orion?"));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Cancel" }));
  });

  it("keeps a small question centred: it does not change while it is open", async () => {
    render(
      <ConfirmDialog
        open
        title="Delete it?"
        description="It is gone at once."
        confirmLabel="Delete"
        onOpenChange={() => undefined}
        onConfirm={() => undefined}
      />,
    );
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.className.split(/\s+/)).toContain("m-auto");
  });

  it("opens from its trigger, named and described, with the close button on the title row", async () => {
    render(<Example />);
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    expect(screen.getByText("Shown in the sidebar.").closest("[role=dialog]")).toBe(dialog);
    expect(dialog.dataset.presentation).toBe("dialog");
    expect(dialog.dataset.size).toBe("sm");
    const header = dialog.querySelector("[data-slot=dialog-header]");
    expect(header?.querySelector("button[aria-label=Close]")).toBeTruthy();
    const footer = dialog.querySelector("[data-slot=dialog-footer]");
    const names = [...(footer?.querySelectorAll("button") ?? [])].map((b) => b.textContent);
    expect(names).toEqual(["Cancel", "Save"]);
  });

  // WebKit (macOS, iOS) sizes a content-height column from its items' flex
  // bases: a `flex-1` (0%) body collapsed every dialog to its header there.
  it("gives its body a content-sized flex basis so WebKit doesn't collapse it", async () => {
    render(<Example />);
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    const body = dialog.querySelector<HTMLElement>("[data-slot=dialog-body]");
    expect(body?.classList.contains("flex-auto")).toBe(true);
    expect(body?.classList.contains("flex-1")).toBe(false);
  });

  it("is never handed a `flex-1` body by a caller, which would undo that on WebKit", () => {
    const root = resolve(__dirname, "../..");
    const offenders: string[] = [];
    for (const entry of readdirSync(root, { recursive: true, encoding: "utf8" })) {
      if (!/\.tsx$/.test(entry) || /\.test\.tsx$/.test(entry)) continue;
      const source = readFileSync(join(root, entry), "utf8");
      for (const tag of source.matchAll(/<(?:DialogBody|SheetBody)\b(?:=>|[^>])*>/g)) {
        if (/\bflex-1\b/.test(tag[0])) offenders.push(entry);
      }
    }
    expect(offenders).toEqual([]);
  });

  it("moves focus in on open, closes on Escape and gives focus back to the trigger", async () => {
    render(<Example />);
    const trigger = screen.getByRole("button", { name: "Rename" });
    trigger.focus();
    fireEvent.click(trigger);
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    // Focus starts on the task, not on the close button that leads the header.
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "Title" })),
    );
    expect(dialog.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(document.activeElement as Element, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(trigger);
  });

  it("hands its content node to a caller's ref and still starts on the first field", async () => {
    const ref = createRef<HTMLDivElement>();
    render(
      <Dialog defaultOpen>
        <DialogContent ref={ref}>
          <DialogHeader>
            <DialogTitle>Rename thread</DialogTitle>
          </DialogHeader>
          <DialogBody>
            <input aria-label="Title" />
          </DialogBody>
        </DialogContent>
      </Dialog>,
    );
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    expect(ref.current).toBe(dialog);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "Title" })),
    );
    fireEvent.keyDown(document.activeElement as Element, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(ref.current).toBeNull();
  });

  it("closes from the close button and from Cancel, and runs Save", async () => {
    const onSave = vi.fn();
    render(<Example onSave={onSave} />);
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    fireEvent.click(await screen.findByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onSave).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    fireEvent.click(await screen.findByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onSave).toHaveBeenCalledTimes(1);
  });

  it("presents as a bottom sheet with a grab handle on the phone layout", async () => {
    stubPhoneLayout(true);
    render(<Example />);
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    const dialog = await screen.findByRole("dialog", { name: "Rename thread" });
    expect(dialog.dataset.presentation).toBe("sheet");
    expect(dialog.querySelector("[data-slot=sheet-grabber]")?.getAttribute("aria-hidden")).toBe(
      "true",
    );
  });
});

function Confirm({ onConfirm }: { onConfirm: () => void }) {
  const [open, setOpen] = useState(true);
  return (
    <ConfirmDialog
      open={open}
      title="Remove the worktree?"
      description="Its folder is deleted."
      confirmLabel="Remove"
      onOpenChange={setOpen}
      onConfirm={onConfirm}
    />
  );
}

describe("ConfirmDialog", () => {
  it("asks with an alert dialog and starts on Cancel", async () => {
    render(<Confirm onConfirm={() => undefined} />);
    const dialog = await screen.findByRole("alertdialog", { name: "Remove the worktree?" });
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Cancel" })),
    );
    expect(
      dialog.querySelector("[data-slot=alert-dialog-footer]")?.lastElementChild?.textContent,
    ).toBe("Remove");
  });

  it("runs the action only on the confirming answer", async () => {
    const onConfirm = vi.fn();
    render(<Confirm onConfirm={onConfirm} />);
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(onConfirm).not.toHaveBeenCalled();

    cleanup();
    render(<Confirm onConfirm={onConfirm} />);
    await act(async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
    });
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });
});
