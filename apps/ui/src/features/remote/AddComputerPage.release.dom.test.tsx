// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

// A release `vite build` folds `DEV_CONNECT` to false (ADR-083).
vi.mock("@/lib/platform/phoneStart", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/platform/phoneStart")>();
  return { ...actual, DEV_CONNECT: false };
});

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return { ...actual, connectProviders: async () => [] };
});

import "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { AddComputerPage } from "./AddComputerPage";
import { readAddInput } from "./addComputer";
import { remoteStore } from "./remoteStore";

await ensureNamespaces(["pairing", "settings"]);

const initial = remoteStore.getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  remoteStore.setState(initial);
});

describe("Add a computer in a release build", () => {
  it("never renders the daemon URL or access token fields", () => {
    remoteStore.setState({ ...initial, phase: "signed_out", user: null });
    const { container } = render(<AddComputerPage />);
    expect(screen.queryByRole("button", { name: /Connect by URL/ })).toBeNull();
    expect(screen.queryByLabelText("Daemon URL")).toBeNull();
    expect(screen.queryByLabelText("Access token")).toBeNull();
    expect(container.querySelector("input[type=password]")).toBeNull();
  });

  it("refuses a pasted daemon link, which only the emulator's deep link may carry", () => {
    expect(readAddInput("rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=t")).toEqual(
      { kind: "invalid", reason: "daemonLinkDevOnly" },
    );
  });
});
