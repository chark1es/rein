// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { request, client, app } = vi.hoisted(() => {
  const request = vi.fn();
  // One client, as the app keeps: a computer without the device hub, so
  // Labs shows no Devices group (ADR-153).
  return {
    request,
    /** The computer in front's policy: none unless a test sets one. */
    app: { managedPolicy: null as { organization: string; locked_settings: string[] } | null },
    client: {
      request,
      devices: null,
      onDevicesChanged: () => () => undefined,
      devicesSwitches: null,
      onDevicesSwitchesChanged: () => () => undefined,
      onSessionEnd: () => () => undefined,
      onBrowserAgentChanged: () => () => undefined,
      // The computer's own browser (ADR-283): this one has none.
      onServerBrowserChanged: () => () => undefined,
      // The agent browser switch reads its setting again on every reconnect.
      onReady: () => () => undefined,
    },
  };
});

vi.mock("@/lib/store/appStore", () => ({
  // The agent browser switch (ADR-148) follows the client in front.
  getClient: () => client,
  onClientChange: () => () => undefined,
  getState: () => ({ localHostId: "atlas", machines: {} }),
  frontMachine: () => "local",
  pushToast: vi.fn(),
  // Labs → Memory names the computer in front only while more than one is
  // connected (ADR-159); this page has one.
  connectedMachines: () => ["atlas"],
  // The auto-memory question asks only about this desktop's own daemon,
  // which this page does not have.
  sliceFor: () => undefined,
  clientFor: () => null,
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      connection: { status: "online" },
      localHostId: "atlas",
      managedPolicy: app.managedPolicy,
    }),
}));

import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { resetAccessStore } from "../access/store";
import { resetCompactionSettingsForTests } from "../compaction/settingsStore";
import { resetGitLabsForTests } from "../git-actions/labs";
import { resetRewindSettingsForTests } from "../rewind/settings";
import { resetSkillsStore } from "../skills/store";
import { GuestSettingsForm } from "./GuestSettings";
import { resetGuestStoreForTests } from "./guestStore";

await ensureNamespaces(["memory", "settings", "thread", "library"]);

beforeEach(() => {
  app.managedPolicy = null;
  resetGuestStoreForTests();
  resetAccessStore();
  resetRewindSettingsForTests();
  resetCompactionSettingsForTests();
  resetGitLabsForTests();
  resetSkillsStore();
  request.mockReset();
  request.mockImplementation(
    (body: { type: string; enabled?: boolean; request?: { type: string; enabled?: boolean } }) => {
      if (body.type === "guest_settings" || body.type === "set_guest_settings") {
        return Promise.resolve({ type: "guest_settings", settings: { enabled: false } });
      }
      if (body.type === "get_git_settings" || body.type === "set_git_fork_prs_enabled") {
        return Promise.resolve({
          type: "git_settings",
          settings: { fork_prs: body.enabled === true },
        });
      }
      if (body.type === "get_rewind_settings" || body.type === "set_rewind_settings_enabled") {
        return Promise.resolve({
          type: "rewind_settings",
          settings: { files_enabled: body.enabled === true },
        });
      }
      if (body.type === "get_compaction_settings" || body.type === "set_compaction_checkpoints") {
        return Promise.resolve({
          type: "compaction_settings",
          settings: { checkpoints: body.enabled === true },
        });
      }
      if (body.type === "skills_list" || body.type === "skills_set_managed_labs") {
        return Promise.resolve({
          type: "skills",
          inventory: {
            skills: [],
            harnesses: [],
            sync: null,
            managed: false,
            managed_labs: body.type === "skills_set_managed_labs" && body.enabled === true,
            disabled: [],
          },
        });
      }
      if (body.type === "skills_conflicts") {
        return Promise.resolve({ type: "skill_conflicts", conflicts: [] });
      }
      if (body.type === "browser" && body.request?.type === "get_settings") {
        return Promise.resolve({
          type: "browser_settings",
          settings: { agent_access: false },
          editable: true,
        });
      }
      if (body.type !== "mcp") throw new Error(`unexpected request ${body.type}`);
      switch (body.request?.type) {
        case "outside_agent_settings":
          return Promise.resolve({ type: "outside_agent_settings", settings: { enabled: false } });
        case "set_outside_agent_settings_enabled":
          return Promise.resolve({
            type: "outside_agent_settings",
            settings: { enabled: body.request.enabled },
          });
        default:
          throw new Error(`unexpected MCP request ${body.request?.type}`);
      }
    },
  );
});

afterEach(async () => {
  cleanup();
  await setLocalePreference("system");
  resetGuestStoreForTests();
  resetAccessStore();
  resetRewindSettingsForTests();
});

describe("Settings → Labs", () => {
  it("says why the managed-skills switch is unavailable when the skills load fails", async () => {
    const fallback = request.getMockImplementation();
    request.mockImplementation((body: { type: string }) =>
      body.type === "skills_list"
        ? Promise.reject(new ReinRequestError(clientProto("internal", "noHost")))
        : fallback?.(body),
    );
    render(<GuestSettingsForm />);
    const alerts = await screen.findAllByRole("alert");
    expect(alerts.length).toBeGreaterThan(0);
    expect(
      (screen.getByRole("switch", { name: "Manage skill folders with rein" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);
  });

  it("keeps managed skill folders off by default and turns them on from the switch", async () => {
    render(<GuestSettingsForm />);
    const name = "Manage skill folders with rein";
    await waitFor(() =>
      expect((screen.getByRole("switch", { name }) as HTMLButtonElement).disabled).toBe(false),
    );
    const toggle = screen.getByRole("switch", { name });
    expect(toggle.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByRole("switch", { name }).getAttribute("aria-checked")).toBe("true"),
    );
    // The computer it is for goes along.
    expect(request).toHaveBeenCalledWith(
      { type: "skills_set_managed_labs", host: "atlas", enabled: true },
      expect.anything(),
    );
  });

  it("keeps outside agents off by default and turns them on from the switch", async () => {
    render(<GuestSettingsForm />);
    const toggle = (await screen.findByRole("switch", {
      name: "Outside agents (OAuth)",
    })) as HTMLButtonElement;
    expect(toggle.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Outside agents (OAuth)" }).getAttribute("aria-checked"),
      ).toBe("true"),
    );
    expect(request).toHaveBeenCalledWith({
      type: "mcp",
      request: { type: "set_outside_agent_settings_enabled", enabled: true },
    });
  });

  it("keeps the guest-link consequences in the Sharing group", async () => {
    render(<GuestSettingsForm />);
    const sharing = (await screen.findByRole("heading", { name: "Sharing" })).closest(".q-group");
    expect(sharing?.textContent).toContain(
      "Turning guest links off ends every existing guest link",
    );
  });

  it("keeps rewind file restore off by default and turns it on from the switch", async () => {
    render(<GuestSettingsForm />);
    const toggle = (await screen.findByRole("switch", {
      name: "Rewind files with Edit from here",
    })) as HTMLButtonElement;
    expect(toggle.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(
        screen
          .getByRole("switch", { name: "Rewind files with Edit from here" })
          .getAttribute("aria-checked"),
      ).toBe("true"),
    );
    expect(request).toHaveBeenCalledWith({
      type: "set_rewind_settings_enabled",
      enabled: true,
    });
  });

  it("keeps compaction checkpoints off by default and turns them on from the switch", async () => {
    render(<GuestSettingsForm />);
    const name = "Compaction checkpoints";
    const toggle = await screen.findByRole("switch", { name });
    await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByRole("switch", { name }).getAttribute("aria-checked")).toBe("true"),
    );
    expect(request).toHaveBeenCalledWith({ type: "set_compaction_checkpoints", enabled: true });
  });

  it("shows the fork pull request switch as an administrator locked it", async () => {
    app.managedPolicy = { organization: "Acme", locked_settings: ["git.forkPullRequests"] };
    const fallback = request.getMockImplementation();
    request.mockImplementation((body: { type: string }) =>
      body.type === "get_git_settings"
        ? Promise.resolve({ type: "git_settings", settings: { fork_prs: true } })
        : fallback?.(body),
    );
    render(<GuestSettingsForm />);
    const toggle = (await screen.findByRole("switch", {
      name: "Open fork pull requests in the main project",
    })) as HTMLButtonElement;
    await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
    expect(toggle.disabled).toBe(true);
    expect(screen.getByText("Managed by Acme")).toBeTruthy();
  });

  it("keeps fork pull requests in the main project off by default and turns them on", async () => {
    render(<GuestSettingsForm />);
    const name = "Open fork pull requests in the main project";
    const toggle = await screen.findByRole("switch", { name });
    await waitFor(() => expect(toggle.hasAttribute("disabled")).toBe(false));
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByRole("switch", { name }).getAttribute("aria-checked")).toBe("true"),
    );
    expect(request).toHaveBeenCalledWith({ type: "set_git_fork_prs_enabled", enabled: true });
  });

  it("shows a failed outside-agent setting load under its switch", async () => {
    request.mockImplementation((body: { type: string; request?: { type: string } }) => {
      if (body.type === "guest_settings") {
        return Promise.resolve({ type: "guest_settings", settings: { enabled: false } });
      }
      if (body.type === "get_rewind_settings") {
        return Promise.resolve({ type: "rewind_settings", settings: { files_enabled: false } });
      }
      if (body.type === "mcp" && body.request?.type === "outside_agent_settings") {
        return Promise.reject(new Error("daemon unavailable"));
      }
      throw new Error(`unexpected request ${body.type}`);
    });
    render(<GuestSettingsForm />);
    expect(await screen.findByText(/daemon unavailable/)).toBeTruthy();
    const group = screen.getByRole("switch", { name: /OAuth/ }).closest(".q-lab");
    expect(group?.querySelector('[role="alert"]')?.textContent).toContain("daemon unavailable");
  });

  it("words a guest-link error the client wrote again when the language changes", async () => {
    const fallback = request.getMockImplementation();
    request.mockImplementation((body: { type: string }) => {
      if (body.type === "get_guest_settings") {
        return Promise.reject(new ReinRequestError(clientProto("internal", "notConnected")));
      }
      return fallback?.(body);
    });
    render(<GuestSettingsForm />);
    const group = (await screen.findByRole("heading", { name: "Sharing" })).closest(".q-group");
    await waitFor(() =>
      expect(group?.querySelector('[role="alert"]')?.textContent).toBe(
        "The daemon is not connected.",
      ),
    );

    await act(() => setLocalePreference("es"));
    expect(group?.querySelector('[role="alert"]')?.textContent).toBe(
      "El daemon no está conectado.",
    );
  });

  it("words a rewind-switch error the client wrote again when the language changes", async () => {
    const fallback = request.getMockImplementation();
    request.mockImplementation((body: { type: string }) => {
      if (body.type === "get_rewind_settings") {
        return Promise.reject(new ReinRequestError(clientProto("internal", "notConnected")));
      }
      return fallback?.(body);
    });
    render(<GuestSettingsForm />);
    const group = (await screen.findByRole("heading", { name: "Threads" })).closest(".q-group");
    await waitFor(() =>
      expect(group?.querySelector('[role="alert"]')?.textContent).toBe(
        "The daemon is not connected.",
      ),
    );

    await act(() => setLocalePreference("ja"));
    expect(group?.querySelector('[role="alert"]')?.textContent).toBe(
      "デーモンに接続されていません。",
    );
  });
});
