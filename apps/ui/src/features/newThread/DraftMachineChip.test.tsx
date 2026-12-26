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
  // Computers whose figures are not known: only their warnings count here.
  clientFor: () => null,
  sliceFor: () => ({ connection: { status: "online" } }),
  chatPlaces: (state: typeof app.state) => state.chatPlaces,
  openNewThreadOn: app.openNewThreadOn,
  rescopeThreadId: (id: string, from: string) => `${from}/${id}`,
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

import {
  reloadAutoMachineForTests,
  setAutomaticMachine,
  setMachinePreference,
} from "@/features/autoMachine/settings";
import { resetHostLoadsForTests, setHostLoad } from "@/features/hostLoad/hostLoadStore";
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
  window.localStorage.clear();
  reloadAutoMachineForTests();
  resetHostLoadsForTests();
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
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "", pull }} fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      expect.objectContaining({ machine: STUDIO }),
      expect.objectContaining({ carry: expect.objectContaining({ text: "", pull }) }),
    );
  });

  it("moves a draft of chips alone, and tells of files that stay", () => {
    const chip = { kind: "thread" as const, threadId: "thr_a", host: "h", title: "Alpha" };
    const pr = { kind: "pr" as const, number: 7, title: "P", url: "https://x.dev/7", repo: "a/b" };
    const draft = { text: "", references: [chip, pr], filesLeft: 2 };
    render(<DraftMachineChip preset={projectDraft} draft={draft} fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    // A thread is named as the other computer in front will see it.
    const references = [{ ...chip, threadId: "local/thr_a" }, pr];
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      expect.objectContaining({ machine: STUDIO }),
      expect.objectContaining({ carry: { ...draft, references } }),
    );
  });

  it("shows the host chip alone while one computer is connected", () => {
    app.state.connected = ["local"];
    render(
      <DraftMachineChip
        preset={projectDraft}
        draft={{ text: "" }}
        fallback={<span>host chip</span>}
      />,
    );
    expect(screen.getByText("host chip")).toBeTruthy();
    expect(screen.queryByTestId("picker")).toBeNull();
  });

  it("offers only the computers the project is on, the draft's own chosen", () => {
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "" }} fallback={null} />);
    expect(screen.getByTestId("picker").getAttribute("data-value")).toBe("local");
    expect((screen.getByRole("button", { name: "Studio" }) as HTMLButtonElement).disabled).toBe(
      false,
    );
    // The box has no checkout of this project: it cannot take the draft.
    expect((screen.getByRole("button", { name: "Box" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("moves the draft into the same project's folder on the chosen computer, with its text", () => {
    render(
      <DraftMachineChip preset={projectDraft} draft={{ text: "fix the build" }} fallback={null} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      { machine: STUDIO, host: "host_studio", workspace: "/home/me/src/api" },
      {
        places: projectDraft.places,
        project: "repo:github.com/acme/api",
        carry: { text: "fix the build", references: [] },
      },
    );
  });

  it("does not remember the computer for the project until a thread starts there", () => {
    window.localStorage.clear();
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "" }} fallback={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Studio" }));
    expect(window.localStorage.getItem("rein.projects.machine")).toBeNull();
  });

  it("moves a chat to any connected computer, as a chat", () => {
    app.state.chatPlaces = [
      { machine: "local", host: "host_mac" },
      { machine: STUDIO, host: "host_studio" },
      { machine: "machine:box", host: "host_box" },
    ];
    render(
      <DraftMachineChip
        preset={{ host: "host_mac", chat: true }}
        draft={{ text: "" }}
        fallback={null}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Box" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      { machine: "machine:box", host: "host_box" },
      { places: app.state.chatPlaces },
    );
  });

  it("offers no automatic choice while the setting is off", () => {
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "" }} fallback={null} />);
    expect(screen.queryByRole("button", { name: "Most free computer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Studio" }).title).toBe("");
  });

  it("moves to the computer with room when asked, and says what each one has", () => {
    setAutomaticMachine(true);
    setMachinePreference("machine:box", "manual");
    setHostLoad("local", {
      memory: "severe",
      disk: "none",
      cpu: "none",
      since: {},
      agents: [],
      agents_by: "memory",
    });
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "fix it" }} fallback={null} />);
    // Being short of memory moves nothing by itself.
    expect(app.openNewThreadOn).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Studio" }).title).toBe("Load not known");
    fireEvent.click(screen.getByRole("button", { name: "Most free computer" }));
    expect(app.openNewThreadOn).toHaveBeenCalledWith(
      { machine: STUDIO, host: "host_studio", workspace: "/home/me/src/api" },
      {
        places: projectDraft.places,
        project: projectDraft.project,
        carry: { text: "fix it", references: [] },
      },
    );
  });

  it("still lets the person choose a computer the automatic choice leaves alone", () => {
    setAutomaticMachine(true);
    setMachinePreference(STUDIO, "manual");
    render(<DraftMachineChip preset={projectDraft} draft={{ text: "" }} fallback={null} />);
    const studio = screen.getByRole("button", { name: "Studio" });
    expect(studio.title).toBe("Only when you choose it");
    fireEvent.click(screen.getByRole("button", { name: "Most free computer" }));
    expect(app.openNewThreadOn).not.toHaveBeenCalled();
    fireEvent.click(studio);
    expect(app.openNewThreadOn).toHaveBeenCalledOnce();
  });
});
