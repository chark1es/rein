// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ResponseBody, WorkflowRequest, WorkflowRunDetail } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { MockWorkflows } from "@/lib/client/mockWorkflows";
import { ensureNamespaces, i18n, STARTUP_NAMESPACES } from "@/lib/i18n";

const hooks = vi.hoisted(() => ({
  clientChange: null as ((client: unknown) => void) | null,
}));
const navigate = vi.fn();
const openThread = vi.fn();
const show = vi.fn();

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: vi.fn(), onEvent: () => () => {}, onReady: () => () => {} }),
  getState: () => ({ connection: { status: "online" }, ui: { route: { kind: "inbox" } } }),
  onClientChange: (listener: (client: unknown) => void) => {
    hooks.clientChange = listener;
    return () => {};
  },
  navigate: (route: unknown) => navigate(route),
  openThread: (id: string) => openThread(id),
  pushToast: () => "toast",
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ connection: { status: "online" }, ui: { route: { kind: "inbox" } } }),
}));

vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => false }));

vi.mock("@/features/notifications/channel", () => ({
  notificationChannel: () => ({ permission: async () => "granted", show }),
  notificationId: () => 7,
}));

import {
  loadRuns,
  parseRunFilter,
  resetWorkflowsPageForTests,
  runFilterText,
  startRun,
  useWorkflowsPage,
  type WorkflowsPageState,
} from "./pageStore";
import {
  applyWorkflowEvent,
  ensureWorkflowEvents,
  getWorkflowsState,
  loadAsks,
  loadWorkflowSettings,
  notifyWorkflowConnection,
  resetWorkflowsForTests,
  setWorkflowRequesterForTests,
  setWorkflowsEnabled,
} from "./store";
import { WorkflowsLabsGroup } from "./WorkflowsLabs";
import { runIdFromPath, WorkflowsPage } from "./WorkflowsPage";

/** The page store as the last render saw it. */
let probed = null as WorkflowsPageState | null;
function Probe() {
  probed = useWorkflowsPage((state) => state);
  return null;
}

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
  await ensureNamespaces(["workflows", "settings", "thread"]);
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
    expect(STARTUP_NAMESPACES as readonly string[]).not.toContain("workflows");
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

  it("does not open a run the previous computer started after a switch", async () => {
    await turnOn();
    ensureWorkflowEvents();
    render(
      <>
        <WorkflowsPage path="/library/workflows" />
        <Probe />
      </>,
    );
    const definitions = screen.getByRole("region", { name: "Definitions" });
    const release = (await within(definitions).findByText("Release")).closest("li") as HTMLElement;
    fireEvent.click(within(release).getByRole("button", { name: "Run" }));
    const form = within(release).getByRole("form", { name: "Start Release" });
    fireEvent.change(within(form).getByLabelText("Version tag"), { target: { value: "v2.8.0" } });
    // The start's reply is held until the computer has changed.
    let reply: (() => void) | null = null;
    setWorkflowRequesterForTests(
      (request) =>
        new Promise<ResponseBody>((resolve, reject) => {
          requests.push(request);
          const answer = () =>
            backend.handle(request, {
              ok: resolve,
              err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
              transient: () => {},
            });
          if (request.type === "start") reply = answer;
          else answer();
        }),
    );
    fireEvent.click(within(form).getByRole("button", { name: "Start run" }));
    await waitFor(() => expect(reply).not.toBeNull());
    act(() => hooks.clientChange?.({ onEvent: () => () => {}, onReady: () => () => {} }));
    await act(async () => {
      reply?.();
    });
    await waitFor(() => expect(probed?.pending["start:release"] ?? false).toBe(false));
    expect(navigate).not.toHaveBeenCalled();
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

  it("says why a cancelled run's agent turn is still stopping", async () => {
    await turnOn();
    const stopping =
      "Stopping the agent's turn failed: the harness is not answering. rein keeps trying, and the next run starts once the turn ends.";
    const answer = (request: WorkflowRequest) =>
      new Promise<ResponseBody>((resolve, reject) =>
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: () => {},
        }),
      );
    setWorkflowRequesterForTests(async (request) => {
      const body = await answer(request);
      if (body.type !== "workflow_run") return body;
      return {
        ...body,
        run: {
          ...body.run,
          summary: { ...body.run.summary, status: "cancelled", detail: stopping },
        },
      };
    });
    render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_release" />);
    expect(await screen.findByText(stopping)).toBeTruthy();
  });

  it("renders a question's body as Markdown, not as `##` and `-`", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows" />);
    const card = await screen.findByRole("region", { name: "Question from Release" });
    expect(within(card).getByRole("heading", { name: "rein 2.7.0" })).toBeTruthy();
    expect(within(card).getAllByRole("listitem").length).toBe(3);
    expect(card.textContent).not.toContain("## ");
  });

  it("describes a schedule in the reader's language", async () => {
    await turnOn();
    await i18n.changeLanguage("es");
    await ensureNamespaces(["workflows", "settings"]);
    try {
      render(<WorkflowsPage path="/library/workflows" />);
      expect(await screen.findByText("A diario · 09:30 (Europe/Berlin)")).toBeTruthy();
      expect(screen.queryByText("Daily at 09:30 (Europe/Berlin)")).toBeNull();
    } finally {
      await i18n.changeLanguage("en");
    }
  });

  it("drops what the previous computer said and re-reads after every handshake", async () => {
    await turnOn();
    render(
      <>
        <WorkflowsPage path="/library/workflows/runs/wfr_demo_release" />
        <Probe />
      </>,
    );
    expect(await screen.findByRole("heading", { name: "Release" })).toBeTruthy();
    await waitFor(() => expect(probed?.runs?.length).toBeGreaterThan(0));

    // A reconnect to the same computer re-reads the lists and the open run:
    // events sent while it was away are not replayed.
    requests = [];
    act(() => notifyWorkflowConnection("ready"));
    await waitFor(() => {
      expect(requests).toContainEqual({ type: "runs", workflow: null, limit: 50 });
      expect(requests).toContainEqual({ type: "list" });
      expect(requests).toContainEqual({ type: "run", run_id: "wfr_demo_release" });
    });

    // A reply still on its way when the computer changes is dropped, and
    // nothing from the old computer stays on screen.
    let release = null as (() => void) | null;
    setWorkflowRequesterForTests(
      (request) =>
        new Promise<ResponseBody>((resolve) => {
          release = () =>
            backend.handle(request, {
              ok: resolve,
              err: () => {},
              transient: () => {},
            });
        }),
    );
    const late = loadRuns();
    act(() => notifyWorkflowConnection("switched"));
    expect(probed?.runs).toBeNull();
    expect(probed?.details).toEqual({});
    await act(async () => {
      release?.();
      await late;
    });
    expect(probed?.runs).toBeNull();
  });

  it("drops settings, questions and a started run that the previous computer sends late", async () => {
    await turnOn();
    ensureWorkflowEvents();
    // Every reply is held until the test lets it through.
    const held: (() => void)[] = [];
    setWorkflowRequesterForTests(
      (request) =>
        new Promise<ResponseBody>((resolve, reject) => {
          held.push(() =>
            backend.handle(request, {
              ok: resolve,
              err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
              transient: () => {},
            }),
          );
        }),
    );
    const settings = loadWorkflowSettings();
    const asks = loadAsks();
    const started = startRun("release", { tag: "v2.8.0", note: "" });
    // The old computer's client stays connected in the background.
    act(() => hooks.clientChange?.({ onEvent: () => () => {}, onReady: () => () => {} }));
    expect(getWorkflowsState().settings).toBeNull();
    expect(getWorkflowsState().asks).toEqual([]);
    await act(async () => {
      for (const release of held) release();
      await Promise.all([settings, asks]);
    });
    expect(getWorkflowsState().settings).toBeNull();
    expect(getWorkflowsState().supported).toBeNull();
    expect(getWorkflowsState().asks).toEqual([]);
    expect(await started).toBeNull();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("narrows the runs to a tag and a subject, and back", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows" />);
    const runs = await screen.findByRole("region", { name: "Recent runs" });
    expect(await within(runs).findByText("Triage new issues")).toBeTruthy();
    const field = within(runs).getByRole("textbox", { name: "Filter runs by tag or subject" });
    fireEvent.change(field, { target: { value: "#app app@v2.7.0" } });
    fireEvent.submit(field);
    await waitFor(() => expect(within(runs).queryByText("Triage new issues")).toBeNull());
    expect(within(runs).getByText("Roll out")).toBeTruthy();
    expect(within(runs).getByText("Waiting for a signal")).toBeTruthy();
    expect(requests).toContainEqual({
      type: "runs",
      workflow: null,
      limit: 50,
      tags: ["app"],
      subject: "app@v2.7.0",
    });
    fireEvent.click(within(runs).getByRole("button", { name: "Clear" }));
    expect(await within(runs).findByText("Triage new issues")).toBeTruthy();
  });

  it("reads `#tag` words as tags and the rest as the subject", () => {
    const filter = parseRunFilter("  #app my   subject #app # ");
    expect(filter).toEqual({ tags: ["app"], subject: "my subject #" });
    expect(parseRunFilter(runFilterText(filter))).toEqual(filter);
    expect(parseRunFilter(" ")).toEqual({ tags: [], subject: null });
  });

  it("does not answer the next step's question with a press on the one before", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_release" />);
    const name = { name: "Question from Release" };
    const first = await screen.findByRole("region", name);
    const hold = within(first).getByRole("button", { name: "Hold" });
    fireEvent.pointerDown(hold);
    // Another device answered, and the next step asks with the same answers.
    const { runs } = backend as unknown as { runs: WorkflowRunDetail[] };
    const run = runs.find(({ summary }) => summary.run_id === "wfr_demo_release");
    if (!run?.summary.ask) throw new Error("No question");
    run.summary = {
      ...run.summary,
      ask: { ...run.summary.ask, step_id: "announce", title: "Announce it?" },
    };
    await act(async () => {
      await loadAsks();
    });
    expect(await screen.findByText("Announce it?")).toBeTruthy();
    const next = screen.getByRole("region", name);
    expect(next).not.toBe(first);
    fireEvent.click(within(next).getByRole("button", { name: "Hold" }), { detail: 1 });
    await act(async () => {});
    expect(requests.some((request) => request.type === "answer")).toBe(false);
  });

  it("sends the signal a run waits for with typed fields", async () => {
    await turnOn();
    render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_rollout" />);
    const card = await screen.findByRole("region", { name: "Signal deploy.finished" });
    // A signal is not a question for the person.
    expect(screen.queryByText("Needs you")).toBeNull();
    const steps = screen.getByRole("region", { name: "Steps" });
    expect(within(steps).getByText("Attempt 2 of 3")).toBeTruthy();
    expect(within(steps).getByText("Waiting for its signal")).toBeTruthy();
    fireEvent.click(within(card).getByRole("button", { name: "Send by hand" }));
    const submit = within(card).getByRole("button", { name: "Send signal" }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.change(within(card).getByLabelText("url"), { target: { value: "https://x.test" } });
    fireEvent.click(within(card).getByRole("radio", { name: "Yes" }));
    expect(submit.disabled).toBe(false);
    const retries = within(card).getByLabelText(/^retries/);
    fireEvent.change(retries, { target: { value: "1.5" } });
    expect(within(card).getByText("Enter a whole number.")).toBeTruthy();
    expect(submit.disabled).toBe(true);
    fireEvent.change(retries, { target: { value: "2" } });
    fireEvent.click(submit);
    await waitFor(() =>
      expect(requests).toContainEqual({
        type: "signal",
        run_id: "wfr_demo_rollout",
        name: "deploy.finished",
        payload: { healthy: true, retries: 2, url: "https://x.test" },
      }),
    );
    expect(await within(steps).findByText("Sleeping")).toBeTruthy();
    expect(within(steps).getByText("Wakes in 10 minutes")).toBeTruthy();
  });

  it("links a child run and its parent, and shows runs with the same tag", async () => {
    await turnOn();
    const answer = (request: WorkflowRequest) =>
      new Promise<ResponseBody>((resolve, reject) =>
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: () => {},
        }),
      );
    setWorkflowRequesterForTests(async (request) => {
      requests.push(request);
      const body = await answer(request);
      if (body.type !== "workflow_run") return body;
      const { run } = body;
      return {
        ...body,
        run: {
          ...run,
          summary: { ...run.summary, parent: { run_id: "wfr_top", step_id: "call" } },
          steps: run.steps.map((entry) =>
            entry.kind === "workflow" ? { ...entry, child_run_id: "wfr_below" } : entry,
          ),
        },
      };
    });
    render(<WorkflowsPage path="/library/workflows/runs/wfr_demo_rollout" />);
    fireEvent.click(await screen.findByRole("button", { name: "Open the run that started it" }));
    const opened = (path: string) => ({ kind: "placeholder", surface: "library", path });
    expect(navigate).toHaveBeenLastCalledWith(opened("/library/workflows/runs/wfr_top"));
    fireEvent.click(screen.getByRole("button", { name: "Open run" }));
    expect(navigate).toHaveBeenLastCalledWith(opened("/library/workflows/runs/wfr_below"));
    fireEvent.click(screen.getByRole("button", { name: "#production" }));
    expect(navigate).toHaveBeenLastCalledWith(opened("/library/workflows"));
    await waitFor(() =>
      expect(requests).toContainEqual({
        type: "runs",
        workflow: null,
        limit: 50,
        tags: ["production"],
      }),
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
