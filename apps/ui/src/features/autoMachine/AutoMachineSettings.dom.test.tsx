// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import "@/lib/i18n";

const app = vi.hoisted(() => ({
  state: {
    connected: ["local", "machine:studio"],
    machines: {
      local: { name: "Mac" },
      "machine:studio": { name: "Studio" },
      "machine:attic": { name: "Attic" },
    } as Record<string, { name: string }>,
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(app.state),
  connectedMachines: () => app.state.connected,
  sliceFor: () => ({ connection: { status: "online" } }),
  clientFor: () => null,
  onMachineReady: () => () => undefined,
}));
vi.mock("@/hooks/use-inbox-input", () => ({
  machineName: (key: string, name?: string) => name ?? key,
}));

import { AutoMachineSettings } from "./AutoMachineSettings";
import { autoMachineSettings, reloadAutoMachineForTests, setMachinePreference } from "./settings";

await ensureNamespaces(["settings", "dialogs"]);

beforeEach(() => {
  window.localStorage.clear();
  reloadAutoMachineForTests();
});
afterEach(cleanup);

it("starts off, and lists the computers once it is on", () => {
  render(<AutoMachineSettings />);
  const automatic = screen.getByRole("switch", { name: "Choose the computer automatically" });
  expect(automatic.getAttribute("aria-checked")).toBe("false");
  expect(screen.queryByText("Studio")).toBeNull();
  fireEvent.click(automatic);
  expect(autoMachineSettings().automatic).toBe(true);
  expect(screen.getByText("Studio")).toBeTruthy();
  expect(screen.getAllByText("Load not known")).toHaveLength(2);
  // Never chosen for anything and not connected: not listed.
  expect(screen.queryByText("Attic")).toBeNull();
});

it("saves a computer's choice, and keeps the row of one that is away", () => {
  window.localStorage.setItem("rein.newThread.autoMachine", JSON.stringify({ automatic: true }));
  reloadAutoMachineForTests();
  setMachinePreference("machine:attic", "manual");
  render(<AutoMachineSettings />);
  expect(screen.getByText("Attic")).toBeTruthy();
  expect(screen.getByText("Offline")).toBeTruthy();
  const studio = screen.getByLabelText("When to use Studio");
  const prefer = [...studio.querySelectorAll("button, [role=radio]")].find(
    (item) => item.textContent === "Prefer",
  );
  fireEvent.click(prefer as Element);
  expect(autoMachineSettings().machines).toEqual({
    "machine:attic": "manual",
    "machine:studio": "prefer",
  });
});
