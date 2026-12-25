// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";
import type { NewThreadPlace, NewThreadTarget } from "@/lib/store/appStore";

const STUDIO = "machine:studio";

const app = vi.hoisted(() => ({
  state: {
    focus: "local" as string | null,
    machines: {
      local: { name: "Mac" },
      "machine:studio": { name: "Studio" },
      "machine:box": { name: "Box" },
    } as Record<string, { name: string }>,
    connected: ["local", "machine:studio", "machine:box"],
    chatPlaces: [] as NewThreadPlace[],
  },
  openNewThreadOn: vi.fn((_place: unknown, _extra?: unknown) => true),
}));

// What a moving draft takes along (its group) has its own test, on the real
// store (groups.store.test.ts).
// The draft's group is groups.ts's to carry (its own tests); here a move is
// the store's, with nothing to carry.
vi.mock("@/features/threads/groups", async () => {
  const store = await import("@/lib/store/appStore");
  return {
    draftGroupTo: () => ({}),
    moveDraftTo: (place: Parameters<typeof store.openNewThreadOn>[0], extra = {}) =>
      store.openNewThreadOn(place, extra),
    moveDraftToChat: () => store.openNewChat(() => ({})),
    moveDraftAfterAdd:
      () =>
      ({ host, workspace, machine }: { host: string; workspace: string; machine: string | null }) =>
        store.openNewThreadOn({ machine: machine ?? "local", host, workspace }, {}),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(app.state),
  connectedMachines: (state: typeof app.state) => state.connected,
  chatPlaces: (state: typeof app.state) => state.chatPlaces,
  openNewThreadOn: app.openNewThreadOn,
}));

vi.mock("@/hooks/use-inbox-input", () => ({
  machineName: (_key: string, name?: string) => name ?? "This computer",
  useInboxInput: () => ({ threads: {} }),
}));

vi.mock("@/features/projects/store", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/projects/store")>();
  return { ...actual, useProjectGroups: () => [] };
});

// The picker as plain buttons: this test is about which computers can be
// chosen and where a choice sends the draft, not the menu itself.
vi.mock("@/components/thread/CompactPicker", () => ({
  CompactPicker: ({
    groups,
    value,
    onChange,
  }: {
    groups: Array<{
      options: Array<{ value: string; label: string; disabled?: boolean; hint?: string }>;
    }>;
    value: string;
    onChange: (value: string) => void;
  }) => (
    <div data-testid="picker" data-value={value}>
      {groups.flatMap((group) =>
        group.options.map((option) => (
          <button
            key={option.value}
            type="button"
            disabled={option.disabled}
            title={option.hint}
            onClick={() => onChange(option.value)}
          >
            {option.label}
          </button>
        )),
      )}
    </div>
  ),
}));

import { DraftMachineChip } from "./DraftMachineChip";

await ensureNamespaces(["dialogs"]);

const projectDraft: NewThreadTarget = {
  host: "host_mac",
  workspace: "/Users/me/api",
  project: "repo:github.com/acme/api",
  places: [
    { machine: "local", host: "host_mac", workspace: "/Users/me/api" },
    { machine: STUDIO, host: "host_studio", workspace: "/home/me/src/api" },
  ],
};

beforeEach(() => {
  app.state.focus = "local";
  app.state.connected = ["local", STUDIO, "machine:box"];
  app.state.chatPlaces = [];
  app.openNewThreadOn.mockClear();
});

afterEach(cleanup);

describe("DraftMachineChip", () => {
  it("moves the draft with its pull request, words or not (ADR-266)", () => {
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "api" },
      number: 7,
      headSha: "abc1234",
      title: "Fix the widget",
    } as const;
    render(<DraftMachineChip preset={projectDraft} text="" pull={pull} fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      expect.objectContaining({ machine: STUDIO }),
      expect.objectContaining({ pull }),
    );
  });

  it("shows the host chip alone while one computer is connected", () => {
    app.state.connected = ["local"];
    render(<DraftMachineChip preset={projectDraft} text="" fallback={<span>host chip</span>} />);
    expect(screen.getByText("host chip")).toBeTruthy();
    expect(screen.queryByTestId("picker")).toBeNull();
  });

  it("offers only the computers the project is on, the draft's own chosen", () => {
    render(<DraftMachineChip preset={projectDraft} text="" fallback={null} />);
    expect(screen.getByTestId("picker").getAttribute("data-value")).toBe("local");
    expect((screen.getByRole("button", { name: "Studio" }) as HTMLButtonElement).disabled).toBe(
      false,
    );
    // The box has no checkout of this project: it cannot take the draft.
    expect((screen.getByRole("button", { name: "Box" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("moves the draft into the same project's folder on the chosen computer, with its text", () => {
    render(<DraftMachineChip preset={projectDraft} text="fix the build" fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      { machine: STUDIO, host: "host_studio", workspace: "/home/me/src/api" },
      {
        places: projectDraft.places,
        project: "repo:github.com/acme/api",
        carry: "fix the build",
      },
    );
  });

  it("does not remember the computer for the project until a thread starts there", () => {
    window.localStorage.clear();
    render(<DraftMachineChip preset={projectDraft} text="" fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(window.localStorage.getItem("rein.projects.machine")).toBeNull();
  });

  it("moves a chat to any connected computer, as a chat", () => {
    app.state.chatPlaces = [
      { machine: "local", host: "host_mac" },
      { machine: STUDIO, host: "host_studio" },
      { machine: "machine:box", host: "host_box" },
    ];
    render(<DraftMachineChip preset={{ host: "host_mac", chat: true }} text="" fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Box" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      { machine: "machine:box", host: "host_box" },
      { places: app.state.chatPlaces },
    );
  });
});
