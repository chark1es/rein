// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type {
  ClientRequest,
  ForgePrStack,
  ForgePrSummary,
  ForgeStackLayer,
  ForgeStackOutcome,
  ResponseBody,
} from "@/gen";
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

import { PrApiProvider } from "../route/usePrRoute";
import { ForgeApi } from "../store";
import { StackMenu } from "./StackMenu";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

const sha = (number: number) => String(number).repeat(40);

function layer(number: number, parent: number | null, base: string): ForgeStackLayer {
  return {
    number,
    title: `Part ${number}`,
    draft: false,
    head_branch: `part-${number}`,
    head_sha: sha(number),
    base_branch: base,
    parent,
    depth: number - 1,
    behind: number === 2,
  };
}

const pin = (number: number, base: string) => ({
  number,
  head_sha: sha(number),
  base_branch: base,
});

const three: ForgePrStack = {
  repo,
  number: 2,
  base_branch: "main",
  layers: [layer(1, null, "main"), layer(2, 1, "part-1"), layer(3, 2, "part-2")],
  merged_base: null,
  complete: true,
};

const summary: ForgePrSummary = {
  repo,
  number: 2,
  title: "Part 2",
  state: "open",
  author: "alice",
  head_branch: "part-2",
  base_branch: "part-1",
  head_sha: sha(2),
  updated_at: "2026-01-02T00:00:00Z",
  web_url: "https://github.com/acme/widget/pull/2",
  checks: "passing",
  review: "approved",
  draft: false,
};

function serve(stack: ForgePrStack | Error, change?: ForgeStackOutcome | Error) {
  mock.request.mockImplementation(async (request) => {
    switch (request.type) {
      case "forge_get_pr_stack":
        if (stack instanceof Error) throw stack;
        return { type: "forge_pr_stack", stack };
      case "forge_get_pr_lifecycle":
        return {
          type: "forge_pr_lifecycle",
          lifecycle: {
            repo,
            number: request.number,
            head_sha: sha(request.number),
            actions: ["merge"],
            merge_methods: ["merge", "squash", "rebase"],
            default_merge_method: "squash",
            merge_blocked: null,
            update_methods: [],
            auto_merge: null,
            merge_queue: null,
            held_workflows: [],
          },
        };
      case "forge_merge_pr_stack":
      case "forge_restack_prs":
        if (!change || change instanceof Error) throw change ?? new Error("no answer");
        return { type: "forge_pr_stack_changed", outcome: change };
      default:
        throw new Error(`unexpected ${request.type}`);
    }
  });
}

const api = () => new ForgeApi((request) => mock.request(request));

function mount(
  change: Partial<ForgePrSummary> = {},
  props: { held?: boolean; partialReviews?: boolean; press?: () => null } = {},
) {
  const calls = { onOpenPr: vi.fn(), onChanged: vi.fn(), press: () => ({ api: api() }) };
  render(
    <PrApiProvider value={api}>
      <StackMenu summary={{ ...summary, ...change }} accountId="acct_1" {...calls} {...props} />
    </PrApiProvider>,
  );
  return calls;
}

const sent = (type: ClientRequest["type"]) =>
  mock.request.mock.calls.map(([request]) => request).filter((request) => request.type === type);

const choose = async (name: RegExp) => {
  fireEvent.click(await screen.findByRole("button", { name: /Stack 2 of 3/ }));
  fireEvent.click(await screen.findByRole("menuitem", { name }));
};

afterEach(() => {
  cleanup();
  mock.request.mockReset();
  mock.toast.mockReset();
});

describe("the stack menu", () => {
  it("opens another layer", async () => {
    serve(three);
    const calls = mount();
    await choose(/#3 Part 3/);
    expect(calls.onOpenPr).toHaveBeenCalledWith(3);
  });

  it("draws nothing for a lone pull request or a daemon without stacks", async () => {
    serve({ ...three, layers: [layer(2, null, "main")] });
    mount();
    await waitFor(() => expect(sent("forge_get_pr_stack")).toHaveLength(1));
    expect(screen.queryByRole("button")).toBeNull();
    cleanup();

    serve(new ReinRequestError(protoError("unsupported", "no stacks here")));
    mount();
    await waitFor(() => expect(sent("forge_get_pr_stack")).toHaveLength(2));
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("offers no change while the page may not send one", async () => {
    serve(three);
    mount({}, { held: true });
    fireEvent.click(await screen.findByRole("button", { name: /Stack 2 of 3/ }));
    const items = (await screen.findAllByRole("menuitem")).slice(-2);
    expect(items).toHaveLength(2);
    for (const item of items) {
      expect(item.getAttribute("aria-disabled")).toBe("true");
    }
  });

  it("merges nothing over reviews that were not all read, but restacks", async () => {
    serve(three);
    mount({}, { partialReviews: true });
    fireEvent.click(await screen.findByRole("button", { name: /Stack 2 of 3/ }));
    const [restack, merge] = (await screen.findAllByRole("menuitem")).slice(-2);
    expect(restack?.getAttribute("aria-disabled")).not.toBe("true");
    expect(merge?.getAttribute("aria-disabled")).toBe("true");
    expect(merge?.textContent).toContain("Some reviews could not be read");
  });

  it("asks again when a confirmed change is sent", async () => {
    serve(three);
    mount({}, { press: () => null });
    fireEvent.click(await screen.findByRole("button", { name: /Stack 2 of 3/ }));
    fireEvent.click((await screen.findAllByRole("menuitem")).at(-2) as HTMLElement);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Restack" }));
    expect((await within(dialog).findByRole("alert")).textContent).toContain("nothing was sent");
    expect(sent("forge_restack_prs")).toHaveLength(0);
  });

  it("does not ask about a merged pull request", () => {
    serve(three);
    mount({ state: "merged" });
    expect(mock.request).not.toHaveBeenCalled();
  });
});

describe("merging a stack", () => {
  it("sends the chosen layers as shown, and only once confirmed", async () => {
    serve(three, {
      action: "merge",
      complete: true,
      steps: [{ number: 1, status: "done", commit: sha(8), message: null }],
      warnings: [],
    });
    const calls = mount();
    await choose(/Merge from the bottom/);
    const dialog = await screen.findByRole("dialog");
    await within(dialog).findByRole("button", { name: "Merge 2 pull requests" });
    fireEvent.click(within(dialog).getByRole("radio", { name: /#1 Part 1/ }));
    const confirm = await within(dialog).findByRole("button", { name: "Merge 1 pull request" });
    await waitFor(() => expect(confirm).toHaveProperty("disabled", false));
    expect(sent("forge_merge_pr_stack")).toHaveLength(0);

    fireEvent.click(confirm);
    expect(await within(dialog).findByText("Merged.")).toBeTruthy();
    expect(sent("forge_merge_pr_stack")).toEqual([
      {
        type: "forge_merge_pr_stack",
        account_id: "acct_1",
        repo,
        base_branch: "main",
        pins: [pin(1, "main")],
        method: "squash",
      },
    ]);
    expect(calls.onChanged).toHaveBeenCalledTimes(1);
  });

  it("says what became of each layer when it stops half way", async () => {
    serve(three, {
      action: "merge",
      complete: false,
      steps: [
        { number: 1, status: "done", commit: sha(8), message: null },
        { number: 2, status: "failed", commit: null, message: "#2 is blocked by a rule" },
      ],
      warnings: ["#3 could not be pointed at main"],
    });
    mount();
    await choose(/Merge from the bottom/);
    const dialog = await screen.findByRole("dialog");
    const confirm = await within(dialog).findByRole("button", { name: "Merge 2 pull requests" });
    await waitFor(() => expect(confirm).toHaveProperty("disabled", false));
    fireEvent.click(confirm);

    expect(await within(dialog).findByText("The stack is only partly merged.")).toBeTruthy();
    expect(within(dialog).getByText("Not changed")).toBeTruthy();
    expect(within(dialog).getByText("#2 is blocked by a rule")).toBeTruthy();
    expect(within(dialog).getByText("#3 could not be pointed at main")).toBeTruthy();
    expect(within(dialog).queryByRole("button", { name: /Merge/ })).toBeNull();
  });

  it("stops at a draft before anything is sent", async () => {
    const [first, second, third] = three.layers as [
      ForgeStackLayer,
      ForgeStackLayer,
      ForgeStackLayer,
    ];
    serve({ ...three, layers: [first, { ...second, draft: true }, third] });
    mount();
    await choose(/Merge from the bottom/);
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByText(/#2 is a draft/)).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Merge 2 pull requests" })).toHaveProperty(
      "disabled",
      true,
    );
  });
});

describe("a change to a stack without an answer", () => {
  it("says that it is not known, and does not offer it again over the same layers", async () => {
    serve(three, new ReinRequestError(clientProto("internal", "requestTimeout")));
    const calls = mount();
    await choose(/Restack/);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Restack" }));
    expect((await within(dialog).findByRole("alert")).textContent).toContain(
      "Whether the stack was changed is not known.",
    );
    expect(within(dialog).queryByRole("button", { name: "Restack" })).toBeNull();
    // The stack is read again meanwhile: the next question is about that one.
    expect(calls.onChanged).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(sent("forge_get_pr_stack").length).toBeGreaterThan(1));
  });
});

describe("restacking", () => {
  it("pins every layer and does not offer the same question after a refusal", async () => {
    serve(three, new ReinRequestError(protoError("conflict", "#3 now ends at another commit")));
    const calls = mount();
    await choose(/Restack/);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Restack" }));
    expect((await within(dialog).findByRole("alert")).textContent).toContain("#3 now ends at");
    expect(sent("forge_restack_prs")).toEqual([
      {
        type: "forge_restack_prs",
        account_id: "acct_1",
        repo,
        number: 2,
        base_branch: "main",
        pins: [pin(1, "main"), pin(2, "part-1"), pin(3, "part-2")],
      },
    ]);
    expect(within(dialog).getByRole("button", { name: "Restack" })).toHaveProperty(
      "disabled",
      true,
    );
    expect(calls.onChanged).toHaveBeenCalledTimes(1);
  });
});
