// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ClientRequest, ForgePrLifecycle, ForgePrSummary, ResponseBody } from "@/gen";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  request: vi.fn<(request: ClientRequest) => Promise<ResponseBody>>(),
  toast: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: mock.request }),
  pushToast: mock.toast,
}));

import { frontApi } from "../route/request";
import { PrActions } from "./PrActions";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const HEAD = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const NEWER = "1111111111111111111111111111111111111111";

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const summary: ForgePrSummary = {
  repo,
  number: 7,
  title: "Fix the widget",
  state: "open",
  author: "alice",
  head_branch: "alice/fix",
  base_branch: "main",
  head_sha: HEAD,
  updated_at: "2026-01-02T00:00:00Z",
  web_url: "https://github.com/acme/widget/pull/7",
  checks: "passing",
  review: "approved",
  draft: false,
};

function lifecycle(change: Partial<ForgePrLifecycle>): ForgePrLifecycle {
  return {
    repo,
    number: 7,
    head_sha: HEAD,
    actions: [],
    merge_methods: ["merge", "squash"],
    default_merge_method: "squash",
    merge_blocked: null,
    update_methods: [],
    auto_merge: null,
    merge_queue: null,
    held_workflows: [],
    ...change,
  };
}

/** Answers reads with `change` and actions with success, or with `refusal`. */
function serve(change: Partial<ForgePrLifecycle>, refusal?: Error) {
  mock.request.mockImplementation(async (request) => {
    if (request.type === "forge_get_pr_lifecycle") {
      return { type: "forge_pr_lifecycle", lifecycle: lifecycle(change) };
    }
    if (request.type !== "forge_apply_pr_lifecycle") throw new Error(`unexpected ${request.type}`);
    if (refusal) throw refusal;
    return {
      type: "forge_pr_lifecycle_applied",
      outcome: {
        action: request.action.type,
        commit: null,
        opened:
          request.action.type === "revert"
            ? { number: 8, web_url: "https://github.com/acme/widget/pull/8" }
            : null,
        in_progress: false,
      },
    };
  });
}

function mount(props: { press?: () => null; partialReviews?: boolean } = {}) {
  const calls = {
    onChanged: vi.fn(),
    onHeadMoved: vi.fn(),
    onOpenPr: vi.fn(),
    press: () => ({ api: frontApi() }),
  };
  const draw = (held: boolean, about = "", more = {}) => (
    <PrActions
      summary={summary}
      accountId="acct_1"
      signal="a"
      about={about}
      held={held}
      {...calls}
      {...props}
      {...more}
    />
  );
  const view = render(draw(false));
  return {
    ...calls,
    hold: () => view.rerender(draw(true)),
    move: () => view.rerender(draw(false, "2")),
    lose: () => view.rerender(draw(false, "", { partialReviews: true })),
  };
}

const sent = () =>
  mock.request.mock.calls
    .map(([request]) => request)
    .filter((request) => request.type === "forge_apply_pr_lifecycle");

const choose = async (name: string | RegExp) => {
  fireEvent.click(await screen.findByRole("button", { name: "More pull request actions" }));
  fireEvent.click(await screen.findByRole("menuitem", { name }));
};

const confirm = async (name: string) => {
  const dialog = await screen.findByRole("alertdialog");
  fireEvent.click(within(dialog).getByRole("button", { name }));
};

afterEach(() => {
  cleanup();
  mock.request.mockReset();
  mock.toast.mockReset();
});

describe("merging", () => {
  it("merges with the picked method, the account and the commit on screen", async () => {
    serve({ actions: ["merge"] });
    const calls = mount();
    await screen.findByRole("button", { name: "Squash and merge" });
    fireEvent.click(screen.getByRole("button", { name: "Choose how to merge" }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Merge" }));
    fireEvent.click(await screen.findByRole("button", { name: "Merge" }));
    expect(sent()).toHaveLength(0);
    await confirm("Merge");
    await waitFor(() => expect(calls.onChanged).toHaveBeenCalledWith("merge"));
    expect(sent()).toEqual([
      {
        type: "forge_apply_pr_lifecycle",
        account_id: "acct_1",
        repo,
        number: 7,
        expected_head: HEAD,
        action: { type: "merge", method: "merge" },
      },
    ]);
  });

  it.each([
    ["merge", "Squash and merge"],
    ["enable_auto_merge", "Merge when ready"],
    ["join_merge_queue", "Add to merge queue"],
  ] as const)("does not %s over reviews that were not all read", async (kind, name) => {
    serve({ actions: [kind, "close"] });
    mount({ partialReviews: true });
    const button = await screen.findByRole("button", { name });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(sent()).toHaveLength(0);
    // Closing rests on no review.
    await choose("Close pull request");
    await waitFor(() => expect(sent()).toMatchObject([{ action: { type: "close" } }]));
  });

  it("takes a merge's question back when the reviews turn out to be incomplete", async () => {
    serve({ actions: ["merge"] });
    const { lose } = mount();
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    await screen.findByRole("alertdialog");
    lose();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(sent()).toHaveLength(0);
  });

  it("takes an open question back once the controls are held", async () => {
    serve({ actions: ["merge"] });
    const { hold } = mount();
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    await screen.findByRole("alertdialog");
    hold();
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(sent()).toHaveLength(0);
  });

  it("asks again when a confirmed action is sent", async () => {
    serve({ actions: ["merge"] });
    mount({ press: () => null });
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    await confirm("Squash and merge");
    await waitFor(() => expect(mock.toast).toHaveBeenCalled());
    expect(sent()).toHaveLength(0);
  });

  it("offers nothing that was read for an earlier round until it was read again", async () => {
    serve({ actions: ["merge"] });
    const { move } = mount();
    const merge = () => screen.getByRole<HTMLButtonElement>("button", { name: "Squash and merge" });
    await screen.findByRole("button", { name: "Squash and merge" });
    move();
    expect(merge().disabled).toBe(true);
    await waitFor(() => expect(merge().disabled).toBe(false));
  });

  it("sends nothing when the question is cancelled", async () => {
    serve({ actions: ["merge"] });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Squash and merge" }));
    await confirm("Cancel");
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(sent()).toHaveLength(0);
  });

  it("says why a merge is blocked instead of offering it", async () => {
    serve({ merge_blocked: "reviews" });
    mount();
    const button = await screen.findByRole("button", { name: "Merge" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByRole("button", { name: "More pull request actions" })).toBeNull();
  });

  it("holds every action when someone pushed since the page was read", async () => {
    serve({ actions: ["merge", "close"], head_sha: NEWER });
    const calls = mount();
    await waitFor(() => expect(calls.onHeadMoved).toHaveBeenCalledExactlyOnceWith(false));
    const button = screen.getByRole<HTMLButtonElement>("button", { name: "Squash and merge" });
    expect(button.disabled).toBe(true);
  });
});

describe("the menu", () => {
  it("closes without a question and removes a queued pull request", async () => {
    serve({ actions: ["leave_merge_queue", "close"], merge_queue: { queued: true, position: 2 } });
    mount();
    expect(await screen.findByText("Position 2 in merge queue")).toBeTruthy();
    await choose("Remove from merge queue");
    await waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0]).toMatchObject({ action: { type: "leave_merge_queue" } });
  });

  it("asks before it deletes the branch, naming it", async () => {
    serve({ actions: ["delete_branch"] });
    mount();
    await choose("Delete branch alice/fix");
    expect(await screen.findByText("Delete alice/fix?")).toBeTruthy();
    expect(sent()).toHaveLength(0);
    await confirm("Delete branch alice/fix");
    await waitFor(() => expect(sent()).toHaveLength(1));
  });

  it("names the workflows it would run", async () => {
    serve({ actions: ["approve_workflows"], held_workflows: ["CI", "Lint"] });
    mount();
    await choose("Approve 2 workflow runs");
    expect(await screen.findByText(/CI and Lint/)).toBeTruthy();
  });

  it("opens the pull request a revert made", async () => {
    serve({ actions: ["revert"] });
    const calls = mount();
    await choose("Revert");
    await confirm("Revert");
    await waitFor(() => expect(calls.onOpenPr).toHaveBeenCalledWith(8));
  });

  it("shows the forge's reason for a refusal and reads the pull request again", async () => {
    serve(
      { actions: ["close"] },
      new ReinRequestError(protoError("forbidden", "GitHub refused: locked")),
    );
    const calls = mount();
    await choose("Close pull request");
    await waitFor(() => expect(calls.onChanged).toHaveBeenCalled());
    expect(mock.toast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "The pull request was not changed.",
        description: "GitHub refused: locked",
      }),
    );
  });

  it("does not say that nothing changed when the answer was lost", async () => {
    serve({ actions: ["close"] }, new ReinRequestError(clientProto("internal", "requestTimeout")));
    const calls = mount();
    await choose("Close pull request");
    await waitFor(() => expect(calls.onChanged).toHaveBeenCalled());
    expect(mock.toast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("What happened to #7") }),
    );
  });
});

describe("a forge without actions", () => {
  it("draws no controls", async () => {
    mock.request.mockRejectedValue(new ReinRequestError(protoError("unsupported", "no")));
    mount();
    await waitFor(() => expect(mock.request).toHaveBeenCalled());
    await Promise.resolve();
    expect(screen.queryAllByRole("button")).toEqual([]);
  });

  it("offers to try again when the read failed", async () => {
    mock.request.mockRejectedValueOnce(new Error("socket closed"));
    mount();
    const retry = await screen.findByRole("button", { name: "Reload actions" });
    serve({ actions: ["close"] });
    fireEvent.click(retry);
    expect(await screen.findByRole("button", { name: "More pull request actions" })).toBeTruthy();
  });
});
