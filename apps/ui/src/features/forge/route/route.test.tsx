// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ClientRequest, ForgeAccount, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

type FakeClient = {
  request: ReturnType<typeof vi.fn<(request: ClientRequest) => Promise<ResponseBody>>>;
  reachableWithin: ReturnType<typeof vi.fn<() => Promise<boolean>>>;
  getSnapshot: () => { status: string };
};

const mock = vi.hoisted(() => {
  const state = {
    focus: "local",
    connection: { status: "online" },
    machines: { local: { name: "Laptop" }, "machine:office": { name: "Office" } } as Record<
      string,
      { name: string }
    >,
    elsewhere: { "machine:office": { connection: { status: "online" } } } as Record<
      string,
      { connection: { status: string } }
    >,
  };
  return { state, clients: {} as Record<string, unknown>, listeners: new Set<() => void>() };
});

vi.mock("@/lib/store/appStore", async () => {
  const { useSyncExternalStore } = await import("react");
  return {
    useApp: (selector: (state: unknown) => unknown) =>
      useSyncExternalStore(
        (listener) => {
          mock.listeners.add(listener);
          return () => mock.listeners.delete(listener);
        },
        () => selector(mock.state),
      ),
    getState: () => mock.state,
    getClient: () => mock.clients[mock.state.focus],
    clientFor: (key: string) => mock.clients[key] ?? null,
    connectedMachines: (state: typeof mock.state) => [state.focus, ...Object.keys(state.elsewhere)],
  };
});

import { prMemory } from "../pageMemory";
import { WriteUnconfirmedError } from "../writeOnce";
import { ACCOUNTS_KEY, accountChoiceKey, resolveAccount } from "./account";
import { chooseRoute, parseChoices, ROUTES_KEY, reloadChoices } from "./choice";
import { AccountPicker, RouteNote, RouteOffer, RoutePicker } from "./RouteControls";
import { computerApi, frontApi, RouteOfflineError } from "./request";
import { type Access, usePrRoute } from "./usePrRoute";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const OFFICE = "machine:office";
const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const account: ForgeAccount = {
  account_id: "acct_office",
  forge: "github",
  base_url: "https://github.com",
  username: "alice",
  display_name: null,
  scopes: [],
  source: "pat",
  created_at: "2026-01-01T00:00:00Z",
};
const posted: ResponseBody = {
  type: "forge_comment_posted",
  comment: {
    comment_id: "c1",
    author: "alice",
    body: "Looks good",
    created_at: "2026-01-02T00:00:00Z",
    updated_at: null,
    web_url: null,
  },
};

function fakeClient(accounts: ForgeAccount[]): FakeClient {
  return {
    request: vi.fn(async (request: ClientRequest): Promise<ResponseBody> => {
      if (request.type === "forge_list_accounts") {
        return { type: "forge_accounts", accounts, capabilities: [], linear: null };
      }
      return posted;
    }),
    reachableWithin: vi.fn(async () => true),
    getSnapshot: () => ({ status: "online" }),
  };
}

let laptop: FakeClient;
let office: FakeClient;

const sent = (client: FakeClient, type: string) =>
  client.request.mock.calls.filter(([request]) => request.type === type).length;

function setOffice(status: string | null) {
  mock.state = {
    ...mock.state,
    elsewhere: status === null ? {} : { [OFFICE]: { connection: { status } } },
  };
  if (status === null) delete mock.clients[OFFICE];
  act(() => {
    for (const listener of [...mock.listeners]) listener();
  });
}

beforeEach(() => {
  window.localStorage.clear();
  reloadChoices();
  laptop = fakeClient([]);
  office = fakeClient([account]);
  mock.clients = { local: laptop, [OFFICE]: office };
  mock.state = {
    ...mock.state,
    elsewhere: { [OFFICE]: { connection: { status: "online" } } },
  };
});
afterEach(cleanup);

describe("requests through a picked computer", () => {
  it("go to that computer's client and no other", async () => {
    await computerApi(OFFICE, "Office").comment(repo, 7, "Looks good");
    expect(sent(office, "forge_comment")).toBe(1);
    expect(laptop.request).not.toHaveBeenCalled();
  });

  it("fail by name when it is offline, without trying another computer", async () => {
    office.reachableWithin.mockResolvedValue(false);
    const api = computerApi(OFFICE, "Office");
    await expect(api.getPr(repo, 7)).rejects.toThrow(/Office is not connected/);
    await expect(api.comment(repo, 7, "Hi")).rejects.toBeInstanceOf(RouteOfflineError);
    expect(office.request).not.toHaveBeenCalled();
    expect(laptop.request).not.toHaveBeenCalled();
  });

  it("are not sent through a client that took the place of the one they began with", async () => {
    const api = computerApi(OFFICE, "Office");
    const paired = fakeClient([account]);
    mock.clients[OFFICE] = paired;
    await expect(api.comment(repo, 7, "Hi")).rejects.toBeInstanceOf(RouteOfflineError);
    expect(paired.request).not.toHaveBeenCalled();
    expect(office.request).not.toHaveBeenCalled();
  });

  it("hold a write back from a connection that only looks open", async () => {
    office.getSnapshot = () => ({ status: "degraded" });
    await expect(computerApi(OFFICE, "Office").comment(repo, 7, "Hi")).rejects.toBeInstanceOf(
      RouteOfflineError,
    );
    expect(office.request).not.toHaveBeenCalled();
  });

  it("show that computer's own refusal", async () => {
    office.request.mockRejectedValue(
      new ReinRequestError(protoError("forbidden", "This device may only view")),
    );
    await expect(computerApi(OFFICE, "Office").comment(repo, 7, "Hi")).rejects.toThrow(
      "This device may only view",
    );
    expect(sent(office, "forge_comment")).toBe(1);
    expect(laptop.request).not.toHaveBeenCalled();
  });

  it("never carry credentials or another computer's thread", async () => {
    const api = computerApi(OFFICE, "Office");
    await expect(api.addAccount("github", "https://github.com", "secret")).rejects.toThrow();
    await expect(api.openPr("thread_1", repo, "Title", "", "main")).rejects.toThrow();
    await expect(api.handToAgent(repo, 7, "thread_1", null)).rejects.toThrow();
    expect(office.request).not.toHaveBeenCalled();
  });
});

describe("writes", () => {
  it("join the same one still on its way through the same client", async () => {
    let answer: (body: ResponseBody) => void = () => {};
    office.request.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    const first = computerApi(OFFICE, "Office").comment(repo, 7, "Looks good");
    const second = computerApi(OFFICE, "Office").comment(repo, 7, "Looks good");
    await waitFor(() => expect(sent(office, "forge_comment")).toBe(1));
    answer(posted);
    expect((await first).comment_id).toBe("c1");
    expect((await second).comment_id).toBe("c1");
    expect(laptop.request).not.toHaveBeenCalled();
  });

  it.each([null, "acct_shared"])(
    "refuses to share one answer across computers with the same account id (%s)",
    async (id) => {
      let answer: (body: ResponseBody) => void = () => {};
      office.request.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
      const first = computerApi(OFFICE, "Office").comment(repo, 7, "Looks good", id);
      await expect(frontApi().comment(repo, 7, "Looks good", id)).rejects.toThrow(
        /still being sent/,
      );
      await waitFor(() => expect(sent(office, "forge_comment")).toBe(1));
      answer(posted);
      expect((await first).comment_id).toBe("c1");
      expect(laptop.request).not.toHaveBeenCalled();
    },
  );

  it("are refused while another account still sends the same one", async () => {
    let answer: (body: ResponseBody) => void = () => {};
    laptop.request.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    const first = frontApi().comment(repo, 7, "Looks good", "acct_1");
    await expect(frontApi().comment(repo, 7, "Looks good", "acct_2")).rejects.toThrow(
      /still being sent with another account/,
    );
    answer(posted);
    expect((await first).comment_id).toBe("c1");
    expect(sent(laptop, "forge_comment")).toBe(1);
  });

  it("say when the answer was lost, and are not sent again", async () => {
    office.request.mockRejectedValue(
      new ReinRequestError(clientProto("internal", "requestTimeout")),
    );
    await expect(computerApi(OFFICE, "Office").comment(repo, 7, "Hi")).rejects.toBeInstanceOf(
      WriteUnconfirmedError,
    );
    expect(sent(office, "forge_comment")).toBe(1);
  });
});

function Harness({ access }: { access: Access }) {
  const route = usePrRoute(repo, access, 0);
  const accountId = route.account.id ?? "none";
  return (
    <>
      <p data-testid="route">{`${route.name}|${route.away}|${accountId}`}</p>
      <RoutePicker route={route} repo={repo} />
      <AccountPicker route={route} repo={repo} />
      {route.offers.length > 0 ? <RouteOffer route={route} repo={repo} /> : null}
      <RouteNote route={route} />
    </>
  );
}

const NO_ACCOUNTS: Access = { accounts: [], capabilities: [] };
const shown = () => screen.getByTestId("route").textContent;

describe("the account on a computer", () => {
  const work = { ...account, account_id: "acct_work", username: "alice-work" };
  const both: Access = { accounts: [account, work], capabilities: [] };

  it("is the only match, the first, or the one picked, and never a stand-in", () => {
    expect(resolveAccount(undefined, repo, undefined)).toMatchObject({ status: "reading" });
    expect(resolveAccount(NO_ACCOUNTS, repo, "acct_work")).toMatchObject({
      status: "ready",
      id: "acct_work",
    });
    expect(resolveAccount(both, repo, undefined)).toMatchObject({
      status: "ready",
      id: "acct_office",
      chosen: false,
    });
    expect(resolveAccount(both, repo, "acct_work")).toMatchObject({
      status: "ready",
      id: "acct_work",
      chosen: true,
    });
    expect(
      resolveAccount({ accounts: [account], capabilities: [] }, repo, "acct_work"),
    ).toMatchObject({ status: "choose", id: null });
    // The list could not be read: the daemon checks the name that was picked.
    expect(resolveAccount("failed", repo, "acct_work")).toMatchObject({ id: "acct_work" });
  });

  it("is chosen for each computer on its own", async () => {
    office = fakeClient([account, work]);
    mock.clients[OFFICE] = office;
    window.localStorage.setItem(
      ACCOUNTS_KEY,
      JSON.stringify({
        [accountChoiceKey(OFFICE, repo)]: "acct_work",
        [accountChoiceKey("local", repo)]: "acct_home",
      }),
    );
    chooseRoute(repo, { machine: OFFICE, name: "Office" });
    render(<Harness access={NO_ACCOUNTS} />);
    expect(await screen.findByText("Through Office as alice-work")).toBeTruthy();
    expect(shown()).toBe("Office|true|acct_work");
    expect(
      screen.getByRole("combobox", { name: "Account for acme/widget: alice-work" }),
    ).toBeTruthy();
  });
});

describe("choosing the computer", () => {
  it("offers one with access but uses it only once picked", async () => {
    render(<Harness access={NO_ACCOUNTS} />);
    const use = await screen.findByRole("button", { name: "Use Office (@alice)" });
    expect(shown()).toBe("Laptop|false|none");

    fireEvent.click(use);
    expect(shown()).toBe("Office|true|acct_office");
    expect(screen.getByText("Through Office as alice")).toBeTruthy();
    expect(JSON.parse(window.localStorage.getItem(ROUTES_KEY) ?? "{}")).toEqual({
      "github:https://github.com/acme/widget": { machine: OFFICE, name: "Office" },
    });
  });

  it("stays on a picked computer that went away, and says so", async () => {
    chooseRoute(repo, { machine: OFFICE, name: "Office" });
    render(<Harness access={{ accounts: [account], capabilities: [] }} />);
    await screen.findByText("Through Office as alice");
    setOffice("offline");
    expect(screen.getByRole("status").textContent).toContain("Office is not connected");
    setOffice(null);
    expect(shown()).toMatch(/^Office\|true/);
  });

  it("remembers nothing of a computer that refuses its accounts, also after the page was left", async () => {
    const memory = prMemory(office as unknown as ReinClient);
    const keep = () => memory.keepList("a list", { prs: [], pages: 1, hasMore: false });
    let refuse: () => void = () => {};
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    office.request.mockImplementation(async () => {
      await refused;
      throw new ReinRequestError(protoError("forbidden", "This device may not"));
    });
    const again = vi.fn();
    memory.onLateEra.add(again);
    keep();
    const view = render(<Harness access={NO_ACCOUNTS} />);
    await waitFor(() => expect(sent(office, "forge_list_accounts")).toBe(1));
    view.unmount();
    await act(async () => refuse());
    expect(memory.lists.get("a list")).toBeUndefined();
    expect(again).toHaveBeenCalledTimes(1);

    // On screen the page hears it itself: told as well, it would ask for ever.
    keep();
    render(<Harness access={NO_ACCOUNTS} />);
    await waitFor(() => expect(memory.lists.get("a list")).toBeUndefined());
    expect(again).toHaveBeenCalledTimes(1);
  });

  it("shows no picker when no other computer has access", async () => {
    office = fakeClient([]);
    mock.clients[OFFICE] = office;
    render(<Harness access={{ accounts: [account], capabilities: [] }} />);
    await waitFor(() => expect(sent(office, "forge_list_accounts")).toBe(1));
    expect(screen.queryByRole("combobox")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("ignores stored choices it cannot read", () => {
    expect(parseChoices("nope")).toEqual({});
    expect(parseChoices('{"a":{"machine":""},"b":{"machine":"local","name":"Mac"}}')).toEqual({
      b: { machine: "local", name: "Mac" },
    });
  });
});
