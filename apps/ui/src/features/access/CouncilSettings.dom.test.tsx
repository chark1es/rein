// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentToolSettings, CouncilReviewer, CouncilSettings } from "@/gen";

type Sent = {
  type: string;
  request?: { type: string; settings?: CouncilSettings; opt_in?: boolean };
};

/** One computer, Desk, that is not in front: everything goes through its own client. */
const fake = vi.hoisted(() => ({
  state: { focus: "front", machines: {}, connection: { status: "online" } },
  slice: {
    connection: { status: "online" },
    managedPolicy: null as { locked_settings: string[] } | null,
  },
  client: { request: (_body: unknown): Promise<unknown> => Promise.reject(new Error("unset")) },
  pushToast: vi.fn(),
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => fake.client,
  clientFor: (key: string) => (key === "desk" ? fake.client : null),
  sliceFor: (key: string) => (key === "desk" ? fake.slice : undefined),
  getState: () => fake.state,
  pushToast: fake.pushToast,
  useApp: <T,>(selector: (state: unknown) => T): T => selector(fake.state),
}));

const { ensureNamespaces } = await import("@/lib/i18n");
await ensureNamespaces(["settings", "common", "thread"]);
const { installPopupStubs } = await import("@/test/popups");
const { resetScopedResourcesForTests } = await import("@/features/settingsScope/resource");
const { resetComputerStoresForTests } = await import("@/features/settingsScope/ScopedPage");
const { CouncilReviewSettings } = await import("./CouncilSettings");

const DESK = { key: "desk", name: "Desk", seed: "desk", online: true, front: false };
const SWITCH = "Let agents ask the council";
const JUDGE: CouncilReviewer = { kind: "generator", generator_id: "tg_judge" };
const CODEX: CouncilReviewer = { kind: "harness", harness: "codex", model: "gpt-5" };

/** Desk's daemon: it stores the council it is sent, unless `refuse` says why not. */
function daemon(council: CouncilSettings | undefined, refuse?: string) {
  let settings: AgentToolSettings = {
    enabled: { by_harness: [], by_machine: [] },
    ...(council ? { council } : {}),
  };
  const sent: Sent[] = [];
  fake.client.request = (raw) => {
    const body = raw as Sent;
    sent.push(body);
    switch (body.type) {
      case "mcp":
        if (body.request?.type === "set_council_settings" && body.request.settings) {
          if (refuse) return Promise.reject(new Error(refuse));
          settings = { ...settings, council: body.request.settings };
        }
        return Promise.resolve({ type: "agent_tools", settings });
      case "list_text_generators":
        return Promise.resolve({
          type: "text_generators",
          generators: [{ id: "tg_judge", name: "Local judge", model: "qwen" }],
        });
      case "list_harness_versions":
        return Promise.resolve({
          type: "harness_versions",
          harnesses: [
            { harness: "codex", installed: "1.0.0" },
            { harness: "opencode", installed: null },
          ],
        });
      case "list_acp_agents":
        return Promise.resolve({
          type: "acp_agents",
          agents: [{ id: "goose", name: "Goose", installed: true, models: [] }],
        });
      case "list_harness_models":
        return Promise.resolve({ type: "harness_models", catalogs: [] });
      default:
        return Promise.reject(new Error(body.type));
    }
  };
  return {
    sent,
    writes: () =>
      sent.flatMap((body) =>
        body.request?.type === "set_council_settings" ? [body.request.settings] : [],
      ),
  };
}

const toggle = () => screen.findByRole("switch", { name: SWITCH });
const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;

async function choose(control: RegExp, option: RegExp) {
  const trigger = await screen.findByRole("combobox", { name: control });
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
  fireEvent.click(await screen.findByRole("option", { name: option }));
}

async function add() {
  await waitFor(() => expect(button("Add reviewer").disabled).toBe(false));
  fireEvent.click(button("Add reviewer"));
}

beforeEach(() => {
  installPopupStubs();
  resetScopedResourcesForTests();
  resetComputerStoresForTests();
  fake.slice.managedPolicy = null;
  fake.pushToast.mockClear();
});

afterEach(cleanup);

describe("council review on one computer", () => {
  it("starts off, says where work goes and reads no provider", async () => {
    const desk = daemon({ enabled: false, threshold: 9, reviewers: [] });
    render(<CouncilReviewSettings computer={DESK} />);
    expect((await toggle()).getAttribute("aria-checked")).toBe("false");
    expect(document.body.textContent).toContain("sent to the provider of every reviewer");
    expect(document.body.textContent).toContain("supervised child threads");
    expect(desk.sent.every((body) => body.type === "mcp")).toBe(true);
  });

  it("is on only once a panel is saved", async () => {
    const desk = daemon({ enabled: false, threshold: 9, reviewers: [] });
    render(<CouncilReviewSettings computer={DESK} />);
    fireEvent.click(await toggle());
    expect(await screen.findByText("Not on yet. Choose reviewers, then save.")).toBeTruthy();
    fireEvent.click(button("Save"));
    expect(await screen.findByText("Add at least one reviewer.")).toBeTruthy();
    expect(desk.writes()).toEqual([]);

    await add();
    await choose(/^Reviewer 1/, /Local judge/);
    await add();
    await choose(/^Reviewer 2/, /Codex/);
    fireEvent.click(button("Save"));
    expect(await screen.findByText("Choose a model.")).toBeTruthy();
    expect(desk.writes()).toEqual([]);
    fireEvent.change(screen.getByRole("combobox", { name: "Model for reviewer 2" }), {
      target: { value: "gpt-5" },
    });
    // An ACP agent may be left to its own model.
    await add();
    await choose(/^Reviewer 3/, /Goose/);
    await choose(/^Passing score/, /^7 out of 10/);
    fireEvent.click(button("Save"));

    await waitFor(() =>
      expect(desk.writes()).toEqual([
        {
          enabled: true,
          threshold: 7,
          reviewers: [
            JUDGE,
            CODEX,
            { kind: "harness", harness: "acp", model: "default", agent_id: "goose" },
          ],
        },
      ]),
    );
    expect(await screen.findByText(/Each of the 3 reviewers must give at least 7/)).toBeTruthy();
    expect(desk.sent.find((body) => body.request?.settings)?.request?.opt_in).toBe(true);
  });

  it("turns off at once with a seat that is gone, keeping the seats stored", async () => {
    const gone: CouncilReviewer = { kind: "generator", generator_id: "tg_gone" };
    const desk = daemon({ enabled: true, threshold: 8, reviewers: [gone] });
    render(<CouncilReviewSettings computer={DESK} />);
    fireEvent.click(await toggle());
    await waitFor(() =>
      expect(desk.writes()).toEqual([{ enabled: false, threshold: 8, reviewers: [gone] }]),
    );
    await waitFor(async () => expect((await toggle()).getAttribute("aria-checked")).toBe("false"));
    expect(desk.sent.every((body) => body.type === "mcp")).toBe(true);
  });

  it("names a missing or repeated reviewer and does not save it", async () => {
    const desk = daemon({
      enabled: true,
      threshold: 9,
      reviewers: [
        { kind: "generator", generator_id: "tg_gone" },
        { kind: "harness", harness: "opencode", model: "m" },
        CODEX,
      ],
    });
    render(<CouncilReviewSettings computer={DESK} />);
    fireEvent.click(await screen.findByRole("button", { name: "Edit reviewers" }));
    expect(await screen.findByText(/^No longer on Desk/)).toBeTruthy();
    expect(await screen.findByText(/^Not installed on Desk/)).toBeTruthy();

    fireEvent.click(button("Remove reviewer 2"));
    await choose(/^Reviewer 1/, /Codex/);
    fireEvent.change(screen.getByRole("combobox", { name: "Model for reviewer 1" }), {
      target: { value: "gpt-5" },
    });
    expect(await screen.findByText(/^Same as reviewer 1/)).toBeTruthy();
    fireEvent.click(button("Save"));
    expect(await screen.findByText("Fix the reviewers marked above.")).toBeTruthy();
    expect(desk.writes()).toEqual([]);

    fireEvent.click(button("Remove reviewer 2"));
    fireEvent.click(button("Save"));
    await waitFor(() =>
      expect(desk.writes()).toEqual([{ enabled: true, threshold: 9, reviewers: [CODEX] }]),
    );
    expect(desk.sent.find((body) => body.request?.settings)?.request?.opt_in).toBe(false);
  });

  it("keeps the edits and says why when the computer refuses", async () => {
    daemon({ enabled: false, threshold: 9, reviewers: [JUDGE] }, "Reviewer 1 cannot run.");
    render(<CouncilReviewSettings computer={DESK} />);
    fireEvent.click(await toggle());
    await screen.findByRole("combobox", { name: "Reviewer 1: Local judge" });
    fireEvent.click(button("Save"));
    await waitFor(() =>
      expect(fake.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ variant: "error", description: "Reviewer 1 cannot run." }),
      ),
    );
    expect(await screen.findByText("Not on yet. Choose reviewers, then save.")).toBeTruthy();
    expect(screen.getByRole("combobox", { name: "Reviewer 1: Local judge" })).toBeTruthy();
  });

  it("offers no switch on a computer that predates it", async () => {
    daemon(undefined);
    render(<CouncilReviewSettings computer={DESK} />);
    expect(await screen.findByText(/^Desk needs an update/)).toBeTruthy();
    expect(screen.queryByRole("switch", { name: SWITCH })).toBeNull();
  });

  it("leaves the seats editable where an administrator locks the switch on", async () => {
    fake.slice.managedPolicy = { locked_settings: ["agentTools.councilReview"] };
    daemon({ enabled: true, threshold: 9, reviewers: [JUDGE] });
    render(<CouncilReviewSettings computer={DESK} />);
    expect(((await toggle()) as HTMLButtonElement).disabled).toBe(true);
    expect(button("Edit reviewers").disabled).toBe(false);
  });
});
