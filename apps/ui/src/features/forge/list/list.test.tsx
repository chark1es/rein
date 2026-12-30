// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ClientRequest, ForgePrState, ForgePrSummary, ResponseBody } from "@/gen";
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
import type { ForgeApi } from "../store";
import {
  matchesRefine,
  NO_REFINE,
  type PrRefine,
  parseViews,
  reloadViews,
  type SavedPrView,
  saveView,
  VIEWS_KEY,
} from "./listView";
import { PrListTools } from "./PrListTools";
import { CloseQuestion, PrRow } from "./PrRow";
import { useRowActions } from "./useRowActions";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const HEAD = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const pr = (number: number, change: Partial<ForgePrSummary> = {}): ForgePrSummary => ({
  repo,
  number,
  title: `Change ${number}`,
  state: "open",
  author: "alice",
  head_branch: `alice/${number}`,
  base_branch: "main",
  head_sha: HEAD,
  updated_at: "2026-01-02T00:00:00Z",
  web_url: `https://github.com/acme/widget/pull/${number}`,
  checks: "passing",
  review: "pending",
  draft: false,
  ...change,
});

beforeEach(() => {
  window.localStorage.clear();
  reloadViews();
});
afterEach(() => {
  cleanup();
  mock.request.mockReset();
  mock.toast.mockReset();
  Reflect.deleteProperty(document, "elementFromPoint");
});

describe("filters and saved views", () => {
  it("matches every word and every chosen filter", () => {
    const row = pr(12, { title: "Fix the login", checks: "failing", state: "draft", draft: true });
    const refine = (change: Partial<PrRefine>) => matchesRefine(row, { ...NO_REFINE, ...change });
    expect(refine({ query: "LOGIN alice #12" })).toBe(true);
    expect(refine({ query: "login bob" })).toBe(false);
    expect(refine({ checks: "failing", drafts: "draft" })).toBe(true);
    expect(refine({ checks: "passing" })).toBe(false);
    expect(refine({ drafts: "ready" })).toBe(false);
  });

  it("never lists a pull request as approved whose reviews were not all read", () => {
    const row = pr(12, { review: "approved", reviews_incomplete: true });
    const shown = (review: PrRefine["review"]) => matchesRefine(row, { ...NO_REFINE, review });
    expect(shown("approved")).toBe(false);
    expect(shown("pending")).toBe(true);
    expect(shown("any")).toBe(true);
  });

  it("saves, applies and deletes a view", async () => {
    const applied = vi.fn<(view: SavedPrView) => void>();
    render(
      <PrListTools
        list="mine"
        lists={["open", "mine"]}
        refine={{ ...NO_REFINE, checks: "failing" }}
        onRefine={vi.fn()}
        onApply={applied}
      />,
    );
    const open = () => fireEvent.click(screen.getByRole("button", { name: /Saved views|Broken/ }));
    open();
    fireEvent.click(await screen.findByRole("menuitem", { name: "Save this view…" }));
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Broken" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const stored = () => parseViews(window.localStorage.getItem(VIEWS_KEY));
    expect(stored()).toEqual([{ ...NO_REFINE, name: "Broken", list: "mine", checks: "failing" }]);

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    open();
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete “Broken”" }));
    expect(stored()).toEqual([]);
  });

  it("replaces a view of the same name, stops at 50 and reads unknown values as any", () => {
    for (let index = 0; index < 50; index += 1) {
      expect(saveView({ ...NO_REFINE, name: `View ${index}`, list: "open" })).toBe(true);
    }
    expect(saveView({ ...NO_REFINE, name: "One more", list: "open" })).toBe(false);
    expect(saveView({ ...NO_REFINE, name: "view 3", list: "mine" })).toBe(true);
    expect(parseViews(window.localStorage.getItem(VIEWS_KEY))).toHaveLength(50);
    expect(parseViews('[{"name":"Old","checks":"gone"},{"name":" "},null]')).toEqual([
      { ...NO_REFINE, name: "Old", list: "open" },
    ]);
    expect(parseViews("[")).toEqual([]);
  });
});

function List({
  rows,
  account = "acct_1",
  guard,
  onUnconfirmed = () => undefined,
  onReadFailed = () => undefined,
}: {
  rows: ForgePrSummary[];
  account?: string | null;
  onUnconfirmed?: (prs: readonly ForgePrSummary[]) => void;
  onReadFailed?: (pr: ForgePrSummary, accountId: string, cause: unknown) => void;
  guard?: () => () => { api: ForgeApi } | null;
}) {
  const [shown, setShown] = useState(rows);
  const actions = useRowActions({
    rows: shown,
    accountId: account,
    ...(guard ? { guard } : {}),
    onUnconfirmed,
    onReadFailed,
    onChanged: (changed: ForgePrSummary, state: ForgePrState) =>
      setShown((current) =>
        current.map((row) => (row.number === changed.number ? { ...row, state } : row)),
      ),
  });
  return (
    <>
      {shown.map((row, index) => (
        <PrRow key={row.number} pr={row} index={index} actions={actions}>
          <button type="button">
            {row.title} {row.state}
          </button>
        </PrRow>
      ))}
      <CloseQuestion actions={actions} />
    </>
  );
}

/** Closes everything except the numbers in `refused`. */
function serve(refused: number[] = []) {
  mock.request.mockImplementation(async (request) => {
    if (request.type === "forge_get_pr") throw new Error("not read");
    if (request.type !== "forge_apply_pr_lifecycle") throw new Error(`unexpected ${request.type}`);
    if (refused.includes(request.number)) {
      throw new ReinRequestError(protoError("forbidden", "you may not close this"));
    }
    return {
      type: "forge_pr_lifecycle_applied",
      outcome: { action: request.action.type, commit: null, opened: null, in_progress: false },
    };
  });
}

const closed = () =>
  mock.request.mock.calls.flatMap(([request]) =>
    request.type === "forge_apply_pr_lifecycle" ? [request.number] : [],
  );
const handle = (number: number) => screen.getByRole("button", { name: `Close #${number}` });

/** Drags from one row's Close button to another row. */
function drag(from: number, to: number) {
  const target = document.querySelector(`[data-pr-number="${to}"]`);
  Object.defineProperty(document, "elementFromPoint", { configurable: true, value: () => target });
  fireEvent.pointerDown(handle(from), { button: 0, pointerId: 1 });
  fireEvent.pointerMove(handle(from), { pointerId: 1 });
  fireEvent.pointerUp(handle(from), { pointerId: 1 });
}

describe("closing from the list", () => {
  it("closes every row a drag passes, only after the question", async () => {
    serve();
    render(<List rows={[pr(1), pr(2, { state: "merged" }), pr(3), pr(4)]} />);
    drag(1, 3);
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Close 2 pull requests?")).toBeTruthy();
    expect(within(dialog).getByText(/Change 3/)).toBeTruthy();
    expect(closed()).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Close 2 pull requests" }));
    await screen.findByText("Change 3 closed");
    expect(closed()).toEqual([1, 3]);
  });

  it("closes nothing when the question is cancelled", async () => {
    serve();
    render(<List rows={[pr(1), pr(2)]} />);
    fireEvent.click(handle(1));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(closed()).toEqual([]);
  });

  it("shows a refusal on its own row and still closes the rest", async () => {
    serve([1]);
    render(<List rows={[pr(1), pr(2)]} />);
    fireEvent.keyDown(handle(1), { key: "ArrowDown", shiftKey: true });
    fireEvent.click(handle(1));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Close 2 pull requests" }));
    await screen.findByText("Change 2 closed");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("#1 was not changed. you may not close this");
    expect(alert.closest("[data-pr-number]")?.getAttribute("data-pr-number")).toBe("1");
    expect(mock.toast).toHaveBeenCalledWith(expect.objectContaining({ variant: "error" }));
  });

  it("tells a lost answer, and a look-up that failed, from a refusal", async () => {
    const close = async () => {
      fireEvent.click(handle(1));
      const dialog = await screen.findByRole("alertdialog");
      fireEvent.click(within(dialog).getByRole("button", { name: /^Close/ }));
      return (await screen.findByRole("alert")).textContent;
    };
    mock.request.mockImplementation(async (request) => {
      if (request.type === "forge_get_pr_lifecycle") throw new Error("the forge is busy");
      throw new ReinRequestError(clientProto("internal", "requestTimeout"));
    });
    const reread = vi.fn();
    render(<List rows={[pr(1)]} onUnconfirmed={reread} />);
    expect(await close()).toContain("Whether #1 was changed is not known.");
    // What the forge has now is read, for the row that may be out of date.
    expect(reread.mock.calls).toEqual([[[pr(1)]]]);
    expect(mock.toast).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "Whether 1 pull request was changed is not known." }),
    );
    cleanup();

    // Its commit has to be looked up first, so nothing was asked of the forge yet.
    render(<List rows={[pr(1, { head_sha: null })]} onUnconfirmed={reread} />);
    expect(await close()).toContain("#1 was not changed. the forge is busy");
    expect(reread).toHaveBeenCalledTimes(1);
    expect(mock.toast).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: "1 pull request was not changed." }),
    );
  });

  it.each([
    ["reading it back", HEAD],
    ["looking up its commit", null],
  ])("tells the page when %s is refused after a close", async (_what, head) => {
    const refusal = new ReinRequestError(protoError("forbidden", "no access"));
    mock.request.mockRejectedValue(refusal);
    const readFailed = vi.fn();
    render(<List rows={[pr(1, { head_sha: head })]} onReadFailed={readFailed} />);
    fireEvent.click(handle(1));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: /^Close/ }));
    await screen.findByRole("alert");
    expect(readFailed).toHaveBeenCalledWith(pr(1, { head_sha: head }), "acct_1", refusal);
  });

  it("closes with the account the question was asked for", async () => {
    serve();
    const view = render(<List rows={[pr(1)]} account="acct_1" />);
    fireEvent.click(handle(1));
    const dialog = await screen.findByRole("alertdialog");
    view.rerender(<List rows={[pr(1)]} account="acct_2" />);
    fireEvent.click(within(dialog).getByRole("button", { name: /^Close/ }));
    await waitFor(() => expect(closed()).toEqual([1]));
    expect(mock.request.mock.calls[0]?.[0]).toMatchObject({ account_id: "acct_1" });
  });

  it("asks again before each close, and stops once the rows are not this account's to act on", async () => {
    let still = true;
    serve();
    const answer = mock.request.getMockImplementation();
    mock.request.mockImplementation(async (request) => {
      still = false;
      if (!answer) throw new Error("not served");
      return answer(request);
    });
    render(<List rows={[pr(1), pr(2)]} guard={() => () => (still ? { api: frontApi() } : null)} />);
    fireEvent.keyDown(handle(1), { key: "ArrowDown", shiftKey: true });
    fireEvent.click(handle(1));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Close 2 pull requests" }));
    expect((await screen.findByRole("alert")).textContent).toContain("nothing was sent");
    expect(closed()).toEqual([1]);
  });

  it("looks a missing commit up, and sends nothing when the row does not fit it any more", async () => {
    const close = async () => {
      fireEvent.click(handle(1));
      const dialog = await screen.findByRole("alertdialog");
      fireEvent.click(within(dialog).getByRole("button", { name: /^Close/ }));
    };
    let still = true;
    let head = HEAD;
    let onLookup = () => {};
    let gone = false;
    serve();
    const answer = mock.request.getMockImplementation();
    mock.request.mockImplementation(async (request) => {
      if (request.type === "forge_get_pr" && gone) {
        return {
          type: "forge_pr",
          pr: { summary: pr(1, { state: "closed" }) },
        } as unknown as ResponseBody;
      }
      if (request.type !== "forge_get_pr_lifecycle") {
        if (!answer) throw new Error("not served");
        return answer(request);
      }
      onLookup();
      return {
        type: "forge_pr_lifecycle",
        lifecycle: { head_sha: head, actions: [gone ? "reopen" : "close"] },
      } as unknown as ResponseBody;
    });
    const draw = (sha: string | null) =>
      render(
        <List
          rows={[pr(1, { head_sha: sha })]}
          guard={() => () => (still ? { api: frontApi() } : null)}
        />,
      );

    // Another commit than the row's shortened one.
    draw(HEAD.slice(0, 12));
    head = "1".repeat(40);
    await close();
    expect((await screen.findByRole("alert")).textContent).toContain("has changed");
    expect(closed()).toEqual([]);
    cleanup();

    // Somebody else closed it: that is what was asked for, and nothing is sent.
    gone = true;
    draw(null);
    await close();
    await screen.findByText("Change 1 closed");
    expect(closed()).toEqual([]);
    gone = false;
    cleanup();

    // Another client or account while it was looked up.
    head = HEAD;
    onLookup = () => {
      still = false;
    };
    draw(null);
    await close();
    expect((await screen.findByRole("alert")).textContent).toContain("nothing was sent");
    expect(closed()).toEqual([]);
    cleanup();

    still = true;
    onLookup = () => {};
    draw(HEAD.slice(0, 12));
    await close();
    await screen.findByText("Change 1 closed");
    expect(closed()).toEqual([1]);
  });

  it("offers nothing without an account that can act", () => {
    render(<List rows={[pr(1)]} account={null} />);
    expect(screen.queryByRole("button", { name: "Close #1" })).toBeNull();
  });
});
