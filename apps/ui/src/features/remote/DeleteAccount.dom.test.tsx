// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import "@/lib/i18n";
import { DeleteAccountButton } from "./DeleteAccount";
import type { AccountDeletion } from "./remoteStore";

await ensureNamespaces(["settings"]);

afterEach(cleanup);

function open(remove: () => Promise<AccountDeletion>, onDone = vi.fn()) {
  render(<DeleteAccountButton remove={remove} onDone={onDone} />);
  fireEvent.click(screen.getByRole("button", { name: "Delete account" }));
  const dialog = screen.getByRole("dialog");
  const input = screen.getByLabelText("Type DELETE to confirm") as HTMLInputElement;
  const confirm = () =>
    screen
      .getAllByRole("button", { name: "Delete account" })
      .find((button) => dialog.contains(button)) as HTMLButtonElement;
  return { dialog, input, confirm, onDone };
}

describe("DeleteAccountButton", () => {
  it("says what is deleted and what is kept", () => {
    const { dialog } = open(vi.fn(async () => ({ ok: true }) as const));
    expect(dialog.textContent).toContain("Delete your rein account?");
    for (const item of [
      "Your rein account and its sign-in record",
      "Every signed-in device and paired computer link",
      "Phone alert registrations",
      "Usage history and account limits",
      "Synced skills",
      "The security log",
    ]) {
      expect(dialog.textContent).toContain(item);
    }
    expect(dialog.textContent).toContain("Your computers keep their own threads");
    expect(dialog.textContent).toContain("Your OrbitID login is not deleted");
  });

  it("deletes only once the confirmation word is typed", async () => {
    const remove = vi.fn(async () => ({ ok: true }) as const);
    const { input, confirm, onDone } = open(remove);
    expect(confirm().disabled).toBe(true);

    fireEvent.change(input, { target: { value: "delete" } });
    expect(confirm().disabled).toBe(true);
    // Submitting the field with the wrong word does nothing either.
    fireEvent.submit(input.form as HTMLFormElement);
    expect(remove).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: "DELETE" } });
    expect(confirm().disabled).toBe(false);
    await act(async () => {
      fireEvent.click(confirm());
    });
    expect(remove).toHaveBeenCalledTimes(1);
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("keeps the dialog open with the reason when the deletion fails", async () => {
    const remove = vi.fn(
      async (): Promise<AccountDeletion> => ({
        ok: false,
        error: { kind: "sent", text: "Too many requests. Try again in a minute." },
      }),
    );
    const { input, confirm, onDone } = open(remove);
    fireEvent.change(input, { target: { value: "DELETE" } });
    await act(async () => {
      fireEvent.click(confirm());
    });

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Your account was not deleted.");
    expect(alert.textContent).toContain("Too many requests. Try again in a minute.");
    expect(onDone).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog")).toBeTruthy();
    // The word stays, so trying again is one click.
    expect(confirm().disabled).toBe(false);
  });
});
