// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ClientRequest, SecretsStatus } from "@/gen";

const daemon = vi.hoisted(() => ({
  requests: [] as ClientRequest[],
  status: null as SecretsStatus | null,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    getClient: () => ({
      request: async (body: ClientRequest) => {
        daemon.requests.push(body);
        if (body.type === "get_secrets_status") {
          return { type: "secrets_status", status: daemon.status };
        }
        if (body.type === "check_secret_reference") {
          return body.reference.endsWith("/field")
            ? { type: "secret_reference_checked", check: { ok: true } }
            : {
                type: "secret_reference_checked",
                check: { ok: false, problem: `1Password could not read ${body.reference}` },
              };
        }
        throw new Error(`unexpected ${body.type}`);
      },
    }),
  };
});

import { ensureNamespaces } from "@/lib/i18n";
import { SecretsSettings } from "./SecretsSettings";

beforeAll(async () => {
  await ensureNamespaces(["secrets"]);
});

afterEach(() => {
  cleanup();
  daemon.requests.length = 0;
});

describe("Settings → Secrets (ADR-151)", () => {
  it("says whether op is installed and signed in, and tests a reference", async () => {
    daemon.status = {
      one_password: {
        installed: true,
        version: "2.31.0",
        mode: "desktop",
        signed_in: true,
        account: "my.1password.com",
      },
      delivered_files: 2,
    };
    render(<SecretsSettings />);
    expect(
      await screen.findByText("Signed in to my.1password.com", {}, { timeout: 5000 }),
    ).toBeTruthy();
    expect(screen.getByText("Installed · 2.31.0")).toBeTruthy();
    expect(screen.getByText("The 1Password app or op signin")).toBeTruthy();
    expect(screen.getByText("2 live")).toBeTruthy();

    const input = screen.getByLabelText("Test a reference");
    fireEvent.change(input, { target: { value: "op://vault/item/field" } });
    fireEvent.click(screen.getByRole("button", { name: "Test" }));
    expect(await screen.findByText("1Password returned a value.")).toBeTruthy();
    fireEvent.change(input, { target: { value: "op://vault/missing" } });
    fireEvent.click(screen.getByRole("button", { name: "Test" }));
    expect(await screen.findByText("1Password could not read op://vault/missing")).toBeTruthy();
    expect(daemon.requests.map((body) => body.type)).toEqual([
      "get_secrets_status",
      "check_secret_reference",
      "check_secret_reference",
    ]);
  });

  it("offers the CLI when it is missing and never claims a sign-in", async () => {
    daemon.status = {
      one_password: {
        installed: false,
        mode: "desktop",
        problem: "the 1Password CLI (op) is not installed on this computer",
      },
      delivered_files: 0,
    };
    render(<SecretsSettings />);
    expect(await screen.findByText("Not installed", {}, { timeout: 5000 })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Install the 1Password CLI" })).toBeTruthy();
    expect(screen.queryByText(/Signed in/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(daemon.requests).toHaveLength(2));
  });
});
