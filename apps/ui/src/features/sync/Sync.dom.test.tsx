// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  InstructionLayer,
  InstructionPutOutcome,
  ResponseBody,
  VaultRequest,
  VaultStatus,
} from "@/gen";
import { ensureNamespaces, i18n, LOCALES } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

const navigate = vi.fn();
const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  clientFor: () => client,
  sliceFor: () => undefined,
  navigate: (route: unknown) => navigate(route),
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ connection: { status: "online" }, ui: { route: { kind: "inbox" } }, machines: {} }),
}));

vi.mock("@/features/remote/computerSignIn", () => ({ attachedToLocalDaemon: () => true }));

import { LayerDraft } from "@/features/instructions/LayerDraft";
import { setInstructionsRequesterForTests } from "@/features/instructions/store";
import type { SettingsComputer } from "@/features/settingsScope/ScopedPage";
import type { ReinClient } from "@/lib/client/client";
import { SyncLabsGroup } from "./SyncLabsGroup";
import { ComputerSync, STATUS_REFRESH_MS } from "./SyncSettings";
import {
  setTrustConfirmerForTests,
  setVaultRequesterForTests,
  setVaultSwitchApiForTests,
} from "./store";

await ensureNamespaces(["sync", "instructions", "settings", "common"]);
beforeAll(installPopupStubs);

const reinClient = client as unknown as ReinClient;
const part: SettingsComputer = {
  computer: { key: "local", name: "atlas", seed: "local", online: true, front: true },
  client: reinClient,
  slice: () => undefined,
};

function status(overrides: Partial<VaultStatus> = {}): VaultStatus {
  return {
    state: "synced",
    account_on: true,
    memory_on: true,
    waiting: 0,
    last_synced_at: null,
    error: null,
    held: [],
    quarantined: [],
    unreadable: 0,
    detached: 0,
    trust: [],
    this_fingerprint: "AB12 CD34 EF56 0789 1A2B",
    notices: [],
    ...overrides,
  };
}

let requests: VaultRequest[];
let current: VaultStatus;
let draftBody: string | null;
let nextPut: InstructionPutOutcome | null;
let keepOnDiscard: boolean;

function answer(request: VaultRequest): ResponseBody {
  requests.push(request);
  switch (request.type) {
    case "draft":
      return {
        type: "vault_draft",
        draft: draftBody
          ? {
              body: draftBody,
              inherit_global: true,
              from_computer: "orion",
              at: "2026-12-21T10:00:00Z",
              draft_rev: 5,
            }
          : null,
      };
    case "use_draft":
      return {
        type: "instruction_put",
        outcome: nextPut ?? { outcome: "saved", layer: layer(draftBody ?? "", 4) },
      };
    case "discard_draft":
      return {
        type: "vault_draft",
        draft:
          keepOnDiscard && draftBody
            ? {
                body: draftBody,
                inherit_global: true,
                from_computer: "orion",
                at: "2026-12-21T10:00:00Z",
                draft_rev: 5,
              }
            : null,
      };
    default:
      return { type: "vault_status", status: current };
  }
}

function layer(body: string, revision: number): InstructionLayer {
  return {
    project: null,
    body,
    inherit_global: true,
    revision,
    updated_at: "2026-12-21T10:00:00Z",
    merged_layers: [],
    merged_into: null,
  };
}

beforeEach(() => {
  requests = [];
  current = status();
  draftBody = null;
  nextPut = null;
  keepOnDiscard = false;
  setVaultRequesterForTests(async (request) => answer(request));
});

afterEach(async () => {
  cleanup();
  setVaultRequesterForTests(null);
  setInstructionsRequesterForTests(null);
  setTrustConfirmerForTests(null);
  setVaultSwitchApiForTests(null);
  await act(async () => {
    await i18n.changeLanguage("en");
  });
});

describe("Settings → Sync (ADR-249)", () => {
  it("says a new computer waits for the key, what waits, and whom to trust", async () => {
    current = status({
      state: "waiting_for_key",
      waiting: 3,
      trust: [
        {
          device_id: "dev_b",
          name: "orion",
          fingerprint: "1111 2222 3333 4444 5555",
          key_changed: false,
        },
      ],
    });
    const decisions: Array<[string, string, boolean]> = [];
    setTrustConfirmerForTests(async (device, fingerprint, trust) => {
      decisions.push([device, fingerprint, trust]);
    });
    render(<ComputerSync part={part} />);
    await screen.findByText("Waiting for a trusted computer to share the key");
    expect(screen.getByText("3 changes waiting to sync")).toBeTruthy();
    expect(
      screen.getByText("Trust orion with end-to-end data (MCP secrets, memory, instructions)?"),
    ).toBeTruthy();
    expect(screen.getByText("1111 2222 3333 4444 5555")).toBeTruthy();
    expect(screen.getByText("AB12 CD34 EF56 0789 1A2B")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Trust" }));
    await waitFor(() => expect(decisions).toEqual([["dev_b", "1111 2222 3333 4444 5555", true]]));
  });

  it("lists held and quarantined records by reason, never by value", async () => {
    current = status({
      held: [
        {
          kind: "prompt",
          id: "global",
          title: "global",
          reason: { reason: "secret", secret: "live_value" },
          at: "2026-12-21T10:00:00Z",
        },
      ],
      quarantined: [
        {
          kind: "memory",
          id: "mem_q",
          title: "",
          reason: { reason: "secret", secret: "api_key" },
          at: "2026-12-21T10:00:00Z",
        },
      ],
      unreadable: 2,
    });
    render(<ComputerSync part={part} />);
    await screen.findByText("Not syncing");
    expect(screen.getByText("Held for review")).toBeTruthy();
    expect(screen.getByText(/Looks like it holds a secret value rein is holding/)).toBeTruthy();
    expect(screen.getByText(/Looks like it holds an API key or access token/)).toBeTruthy();
    expect(screen.getByText("Title hidden because it holds the secret")).toBeTruthy();
    expect(screen.getByText(/2 changes from other computers couldn't be opened yet/)).toBeTruthy();
  });

  it("offers to copy another account's notes in", async () => {
    current = status({ detached: 4 });
    render(<ComputerSync part={part} />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Copy my memory into this account" }),
    );
    await waitFor(() => expect(requests.map((r) => r.type)).toContain("copy_into_account"));
  });

  // Final council C P1-16: a round finishes after the action that started
  // it returned; the open page follows it without being left and reopened.
  it("follows the status while the page is open", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      current = status({ state: "syncing", waiting: 2 });
      render(<ComputerSync part={part} />);
      await screen.findByText("2 changes waiting to sync");
      current = status({ state: "synced", waiting: 0 });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(STATUS_REFRESH_MS + 10);
      });
      await waitFor(() => expect(screen.queryByText("2 changes waiting to sync")).toBeNull());
      expect(screen.getByText("Up to date")).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("never calls records refused for a limit up to date", async () => {
    current = status({ state: "limited", waiting: 1 });
    render(<ComputerSync part={part} />);
    await screen.findByText("Some changes wait: your account reached a sync limit.");
    expect(screen.queryByText("Up to date")).toBeNull();
  });

  it("speaks every language", async () => {
    for (const state of ["waiting_for_key", "limited"] as const) {
      current = status({ state, waiting: 2 });
      for (const locale of LOCALES) {
        await act(async () => {
          await i18n.changeLanguage(locale);
        });
        await ensureNamespaces(["sync", "instructions"]);
        render(<ComputerSync part={part} />);
        await waitFor(() => expect(document.body.textContent).not.toContain("status.label"));
        expect(document.body.textContent, `${state} ${locale}`).not.toMatch(
          /\bsync:|status\.|waiting_/,
        );
        cleanup();
      }
    }
  });
});

describe("the Labs switch", () => {
  it("keeps its switch, and the hint's room, for someone who is signed out", async () => {
    setVaultSwitchApiForTests({ read: async () => null, write: async () => null });
    const { container } = render(<SyncLabsGroup />);
    const toggle = screen.getByRole("switch");
    await screen.findByText("Sign in to rein-connect to sync between computers.");
    // The same switch, off and not usable: its row does not change shape.
    expect(screen.getByRole("switch")).toBe(toggle);
    expect(toggle.hasAttribute("data-disabled")).toBe(true);
    const held = [...container.querySelectorAll<HTMLElement>(".s [data-text]")];
    expect(held.some((node) => node.dataset.text?.startsWith("Keep memory"))).toBe(true);
  });

  it("is off by default and turns the account's switch", async () => {
    const writes: boolean[] = [];
    setVaultSwitchApiForTests({
      read: async () => ({ vault_sync: false }),
      write: async (on) => {
        writes.push(on);
        return { vault_sync: on };
      },
    });
    render(<SyncLabsGroup />);
    const toggle = await screen.findByRole("switch", {
      name: "Sync memory and instructions (end-to-end encrypted)",
    });
    await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
    fireEvent.click(toggle);
    await waitFor(() => expect(writes).toEqual([true]));
    expect(await screen.findByRole("button", { name: "Open" })).toBeTruthy();
  });
});

describe("a layer edited on two computers", () => {
  it("shows both texts and saves mine", async () => {
    draftBody = "Use pnpm.\nPrefer small commits.";
    const changed: InstructionLayer[] = [];
    render(
      <LayerDraft
        client={reinClient}
        layer={{ kind: "global" }}
        current={layer("Use bun.", 3)}
        onChanged={(next) => changed.push(next)}
        refusalText={() => "refused"}
      />,
    );
    await screen.findByText("Edited on two computers at once");
    expect(
      screen.getByText("orion's version is in use. Yours is kept here, so nothing was lost."),
    ).toBeTruthy();
    expect(screen.getByLabelText("In use").textContent).toContain("Use bun.");
    expect(screen.getByLabelText("Yours").textContent).toContain("Prefer small commits.");
    fireEvent.click(screen.getByRole("button", { name: "Use mine" }));
    await waitFor(() => expect(changed.map((next) => next.revision)).toEqual([4]));
    expect(requests.map((r) => r.type)).toEqual(["draft", "use_draft"]);
  });

  it("keeps theirs on request", async () => {
    draftBody = "Mine.";
    render(
      <LayerDraft
        client={reinClient}
        layer={{ kind: "global" }}
        current={layer("Theirs.", 3)}
        onChanged={() => {}}
        refusalText={() => "refused"}
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Keep theirs" }));
    await waitFor(() => expect(screen.queryByText("Edited on two computers at once")).toBeNull());
    expect(requests.map((r) => r.type)).toEqual(["draft", "discard_draft"]);
    // Final council round 2, A4: names the draft and the layer it showed.
    expect(requests[1]).toMatchObject({ draft_rev: 5, base_revision: 3 });
  });

  // Council A A4: a pull between showing the dialog and pressing "Use mine"
  // moved the layer on; nothing is saved, the editor hears of the newer
  // layer, and the dialog compares again.
  it("names what it showed and compares again when a pull moved the layer", async () => {
    draftBody = "Mine.";
    nextPut = { outcome: "stale", current: layer("Theirs, newer.", 4) };
    const stale: InstructionLayer[] = [];
    const changed: InstructionLayer[] = [];
    render(
      <LayerDraft
        client={reinClient}
        layer={{ kind: "global" }}
        current={layer("Theirs.", 3)}
        onChanged={(next) => changed.push(next)}
        onStale={(next) => stale.push(next)}
        refusalText={() => "refused"}
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Use mine" }));
    expect(
      await screen.findByText("These instructions changed again. Look at them and try once more."),
    ).toBeTruthy();
    expect(requests[1]).toMatchObject({ type: "use_draft", base_revision: 3, draft_rev: 5 });
    expect(stale.map((next) => next.revision)).toEqual([4]);
    expect(changed).toEqual([]);
    expect(requests.map((r) => r.type)).toEqual(["draft", "use_draft", "draft"]);
  });

  // Final council round 2, A4: "Keep theirs" after a pull moved the layer
  // forgets nothing; the dialog reads the layer again and compares.
  it("keeps the draft when the layer moved since it was shown", async () => {
    draftBody = "Mine.";
    keepOnDiscard = true;
    setInstructionsRequesterForTests(async () => ({
      type: "instruction_layer",
      layer: layer("Theirs, newer.", 4),
    }));
    const stale: InstructionLayer[] = [];
    render(
      <LayerDraft
        client={reinClient}
        layer={{ kind: "global" }}
        current={layer("Theirs.", 3)}
        onChanged={() => {}}
        onStale={(next) => stale.push(next)}
        refusalText={() => "refused"}
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Keep theirs" }));
    expect(
      await screen.findByText("These instructions changed again. Look at them and try once more."),
    ).toBeTruthy();
    expect(requests[1]).toMatchObject({ type: "discard_draft", base_revision: 3, draft_rev: 5 });
    expect(stale.map((next) => next.revision)).toEqual([4]);
    expect(screen.getByText("Edited on two computers at once")).toBeTruthy();
  });
});
