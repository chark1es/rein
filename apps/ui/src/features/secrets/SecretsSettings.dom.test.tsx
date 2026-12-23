// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ClientRequest, SecretsStatus } from "@/gen";

const daemon = vi.hoisted(() => ({
  requests: [] as ClientRequest[],
  timeouts: [] as (number | undefined)[],
  status: null as SecretsStatus | null,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = {
    request: async (body: ClientRequest, options: { timeoutMs?: number } = {}) => {
      daemon.requests.push(body);
      daemon.timeouts.push(options.timeoutMs);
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
  };
  return {
    ...actual,
    getClient: () => client,
    // One computer, in front: Settings reaches it through the scope (ADR-159).
    clientFor: () => client,
    connectedMachines: () => ["local"],
    sliceFor: () => ({ connection: { status: "online" }, daemonMachineId: null }),
  };
});

import { ensureNamespaces } from "@/lib/i18n";
import {
  SECRET_CHECK_TIMEOUT_MS,
  SECRET_STATUS_TIMEOUT_MS,
  SecretsSettings,
} from "./SecretsSettings";

beforeAll(async () => {
  await ensureNamespaces(["secrets"]);
});

afterEach(() => {
  cleanup();
  daemon.requests.length = 0;
  daemon.timeouts.length = 0;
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
    // GPT P1: the app waits as long as the daemon's 45-second read, plus a
    // little for the round trip, instead of the default 10 seconds.
    expect(SECRET_CHECK_TIMEOUT_MS).toBeGreaterThan(45_000);
    expect(daemon.timeouts).toEqual([
      SECRET_STATUS_TIMEOUT_MS,
      SECRET_CHECK_TIMEOUT_MS,
      SECRET_CHECK_TIMEOUT_MS,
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
    fireEvent.click(screen.getByRole("button", { name: /^Check again/ }));
    await waitFor(() => expect(daemon.requests).toHaveLength(2));
  });

  it("says why secret cards are off when the computer's folder is not private", async () => {
    daemon.status = {
      one_password: { installed: true, mode: "desktop", signed_in: true },
      delivered_files: 0,
      files_problem:
        "/data/secret-files belongs to another account; rein will not keep secrets there",
    };
    render(<SecretsSettings />);
    expect(
      await screen.findByText(/Secret cards are off on this computer/, {}, { timeout: 5000 }),
    ).toBeTruthy();
    expect(screen.getByText(/belongs to another account/)).toBeTruthy();
    expect(screen.queryByText("Secret files on this computer")).toBeNull();
  });
});
