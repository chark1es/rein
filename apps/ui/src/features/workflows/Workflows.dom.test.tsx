// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { join } from "node:path";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ResponseBody, WorkflowRequest } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { MockWorkflows } from "@/lib/client/mockWorkflows";
import { ensureNamespace, i18n } from "@/lib/i18n";

const navigate = vi.fn();
const openThread = vi.fn();
const show = vi.fn();

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn(), onEvent: () => () => {}, onReady: () => () => {} }),
  getState: () => ({ connection: { status: "online" }, ui: { route: { kind: "inbox" } } }),
  onClientChange: () => () => {},
  navigate: (route: unknown) => navigate(route),
  openThread: (id: string) => openThread(id),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ connection: { status: "online" }, ui: { route: { kind: "inbox" } } }),
}));

vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => false }));

vi.mock("@/features/notifications/channel", () => ({
  notificationChannel: () => ({ permission: async () => "granted", show }),
  notificationId: () => 7,
}));

import { resetWorkflowsPageForTests } from "./pageStore";
import {
  applyWorkflowEvent,
  getWorkflowsState,
  loadWorkflowSettings,
  resetWorkflowsForTests,
  setWorkflowRequesterForTests,
  setWorkflowsEnabled,
} from "./store";
import { WorkflowsLabsGroup } from "./WorkflowsLabs";
import { runIdFromPath, WorkflowsPage } from "./WorkflowsPage";

let backend: MockWorkflows;
let requests: WorkflowRequest[];

function useBackend(): void {
  backend = new MockWorkflows();
  requests = [];
  setWorkflowRequesterForTests(
    (request) =>
      new Promise<ResponseBody>((resolve, reject) => {
        requests.push(request);
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: (event) => queueMicrotask(() => applyWorkflowEvent(event)),
        });
      }),
  );
}

beforeAll(async () => {
  await ensureNamespace("workflows");
});

beforeEach(() => {
  resetWorkflowsForTests();
  resetWorkflowsPageForTests();
  navigate.mockReset();
  openThread.mockReset();
  show.mockReset();
  useBackend();
});

afterEach(() => {
  cleanup();
  setWorkflowRequesterForTests(null);
});

async function turnOn(): Promise<void> {
  await act(async () => {
    await loadWorkflowSettings();
    await setWorkflowsEnabled(true);
  });
}

describe("workflow strings", () => {
  it("stay out of the startup bundle and load with the page", async () => {
    // The i18n module imports English catalogues statically; this one must not be.
    const source = readFileSync(join(__dirname, "../../lib/i18n/index.ts"), "utf8");
    expect(source).not.toMatch(/^import .*workflows\.json";$/m);
    expect(i18n.t("workflows:title")).toBe("Workflows");
  });
});

describe("the Workflows page", () => {
  it("says workflows are off and turns them on from there", async () => {
    await act(async () => {
      await loadWorkflowSettings();
    });
    render(<WorkflowsPage path="/library/workflows" />);
    expect(screen.getByText("Workflows are off on this computer")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Turn on workflows" }));
    expect(await screen.findByText("Definitions")).toBeTruthy();
    expect(requests).toContainEqual({ type: "set_settings", settings: { enabled: true } });
  });

  it("lists definitions with a broken file's error, runs and the open question", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows" />);
    expect(await screen.findByText("Tag v2.7.0 and publish?")).toBeTruthy();
    const definitions = await screen.findByRole("region", { name: "Definitions" });
    expect(await within(definitions).findByText("Release")).toBeTruthy();
    expect(screen.getByText(/unknown field `comand`/)).toBeTruthy();
    expect(screen.getByText("Can't run")).toBeTruthy();
    expect(screen.getByText("Daily at 09:30 (Europe/Berlin)")).toBeTruthy();
    const runs = screen.getByRole("region", { name: "Recent runs" });
    expect(within(runs).getByText("Triage new issues")).toBeTruthy();
    expect(within(runs).getAllByText("Failed").length).toBeGreaterThan(0);
  });

  it("answers a question with one of its choices", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows" />);
    const card = await screen.findByRole("region", { name: "Question from Release" });
    fireEvent.click(within(card).getByRole("button", { name: "Hold" }));
    await waitFor(() =>
      expect(requests).toContainEqual({
        type: "answer",
        run_id: "wfr_demo_release",
        step_id: "ship",
        choice: "Hold",
      }),
    );
    await waitFor(() => expect(getWorkflowsState().asks).toHaveLength(0));
  });

  it("starts a run from the payload form, which needs its required fields", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows" />);
    const definitions = screen.getByRole("region", { name: "Definitions" });
    const release = (await within(definitions).findByText("Release")).closest("li") as HTMLElement;
    fireEvent.click(within(release).getByRole("button", { name: "Run" }));
    const form = within(release).getByRole("form", { name: "Start Release" });
    const submit = within(form).getByRole("button", { name: "Start run" }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Version tag"), { target: { value: "v2.8.0" } });
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);
    await waitFor(() =>
      expect(requests).toContainEqual({
        type: "start",
        workflow: "release",
        payload: { tag: "v2.8.0", note: "" },
      }),
    );
    await waitFor(() =>
      expect(navigate).toHaveBeenCalledWith({
        kind: "placeholder",
        surface: "library",
        path: "/library/workflows/runs/wfr_demo_new_1",
      }),
    );
  });

  it("shows a run's steps, opens an agent's thread and retries an interrupted step", async () => {
    await turnOn();
    const { unmount } = render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_release" />);
    expect(await screen.findByRole("heading", { name: "Release" })).toBeTruthy();
    const steps = screen.getByRole("region", { name: "Steps" });
    expect(within(steps).getByText("tests")).toBeTruthy();
    fireEvent.click(within(steps).getByRole("button", { name: "Open thread" }));
    expect(openThread).toHaveBeenCalledWith("thr_a");
    unmount();

    render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_failed" />);
    expect(await screen.findByText("Interrupted")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry step" }));
    await waitFor(() =>
      expect(requests).toContainEqual({ type: "retry", run_id: "wfr_demo_failed" }),
    );
  });

  it("names a run's address", () => {
    expect(runIdFromPath("/library/workflows/runs/wfr_1")).toBe("wfr_1");
    expect(runIdFromPath("/library/workflows")).toBeNull();
    expect(runIdFromPath("/library/skills")).toBeNull();
  });
});

describe("questions while the page is closed", () => {
  it("raise one notification per question and a count", async () => {
    await turnOn();
    const ask = {
      run_id: "wfr_x",
      workflow: "deploy",
      workflow_title: "Deploy",
      step_id: "go",
      title: "Deploy to production?",
      body: null,
      choices: ["Deploy", "Wait"],
      asked_at: new Date().toISOString(),
    };
    const event = {
      type: "workflow_changed" as const,
      reason: "ask" as const,
      workflow: "deploy",
      run_id: "wfr_x",
      ask,
    };
    applyWorkflowEvent(event);
    applyWorkflowEvent(event);
    await waitFor(() => expect(show).toHaveBeenCalledTimes(1));
    expect(show.mock.calls[0]?.[0]).toMatchObject({
      title: "Deploy needs you",
      body: "Deploy to production?",
    });
    expect(getWorkflowsState().asks.some((entry) => entry.run_id === "wfr_x")).toBe(true);
  });
});

describe("Settings → Labs → Workflows", () => {
  it("is a switch that is off until turned on", async () => {
    render(<WorkflowsLabsGroup />);
    const toggle = await screen.findByRole("switch", { name: "Workflows" });
    await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
    fireEvent.click(toggle);
    await waitFor(() => expect(getWorkflowsState().settings?.settings.enabled).toBe(true));
    expect(screen.getByRole("button", { name: "Open" })).toBeTruthy();
  });

  it("is hidden on a computer whose rein predates workflows", async () => {
    setWorkflowRequesterForTests(() =>
      Promise.reject(new ReinRequestError(clientProto("unsupported", "workflowsUnsupported"))),
    );
    const { container } = render(<WorkflowsLabsGroup />);
    await waitFor(() => expect(getWorkflowsState().supported).toBe(false));
    expect(container.textContent).toBe("");
  });
});
