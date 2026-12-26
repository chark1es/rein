// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { McpRequest, McpServerView, McpSignIn, ResponseBody } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { setLibrarySelected } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { pauseBeforeConfirming } from "@/test/twoStep";
import { serverStatus } from "./labels";
import { McpPage } from "./McpPage";
import { applyMcpEvent, loadMcpServers, resetMcpStore, setMcpRequesterForTests } from "./store";

await ensureNamespaces(["dialogs", "library", "settings"]);

const server: McpServerView = {
  id: "srv-1",
  name: "linear",
  status: "error",
  tool_count: 0,
  tags: [],
  last_error: "it needs you to sign in (it answered HTTP 401 Unauthorized)",
  transport: { type: "http", url: "https://mcp.linear.test/mcp", header_keys: [] },
  enabled: { by_machine: [], by_harness: [] },
  runs_on: null,
  shared_to: [],
  imported_from: null,
  updated_at: "2026-12-11T10:00:00.000Z",
  apps_enabled: true,
  sign_in: "needed",
};

const page = "https://auth.linear.test/authorize?client_id=c&state=s";
const callback = "127.0.0.1:41873/callback?code=c&state=s";

async function show(
  answer: (request: McpRequest) => ResponseBody | Error | undefined,
  view: McpServerView = server,
): Promise<McpRequest[]> {
  const requests: McpRequest[] = [];
  setMcpRequesterForTests(async (request) => {
    requests.push(request);
    const found = answer(request);
    if (found instanceof Error) throw found;
    return found ?? { type: "mcp_servers", servers: [view] };
  });
  await loadMcpServers();
  setLibrarySelected("linear");
  render(<McpPage />);
  return requests;
}

const link: McpSignIn = {
  server: "linear",
  authorization_url: page,
  host: "auth.linear.test",
  redirect_uri: "http://127.0.0.1:41873/callback",
  expires_at: "2026-12-11T10:10:00.000Z",
};
const started: ResponseBody = { type: "mcp_sign_in", sign_in: link };

const refusal = (message: string) =>
  new ReinRequestError({ code: "invalid_request", message, hint: null });

const press = (name: string) =>
  act(async () => {
    fireEvent.click(screen.getByRole("button", { name }));
  });

beforeAll(installPopupStubs);
beforeEach(() => {
  resetMcpStore();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  setMcpRequesterForTests(null);
  setLibrarySelected("");
});

describe("Signing in to an MCP server", () => {
  it("names the site before it opens it, and takes the address from another device", async () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    const requests = await show((request) => {
      if (request.type === "sign_in") return started;
      if (request.type === "finish_sign_in")
        return {
          type: "mcp_server",
          server: { ...server, status: "ready", sign_in: "signed_in", last_error: null },
        };
      return undefined;
    });
    expect(screen.getByText("Needs sign-in")).toBeTruthy();
    // The daemon's words are for agents; the card says what to do.
    expect(screen.queryByText(/401/)).toBeNull();

    await press("Sign in");
    expect(screen.getByText("auth.linear.test")).toBeTruthy();
    expect(open).not.toHaveBeenCalled();
    await press("Open sign-in page");
    expect(open).toHaveBeenCalledWith(page, "_blank", "noopener,noreferrer");

    fireEvent.change(screen.getByLabelText("Address of the last page"), {
      target: { value: callback },
    });
    await press("Finish");
    expect(requests).toContainEqual({ type: "finish_sign_in", name: "linear", address: callback });
    expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
    expect(screen.queryByLabelText("Address of the last page")).toBeNull();
  });

  it("keeps a pasted address when it is refused, and says why beside it", async () => {
    await show((request) =>
      request.type === "finish_sign_in" ? refusal("no sign-in is waiting") : undefined,
    );
    // After a reload the field opens without starting a new sign-in.
    await press("Paste address");
    const field = screen.getByLabelText<HTMLInputElement>("Address of the last page");
    fireEvent.change(field, { target: { value: callback } });
    await press("Finish");
    expect(screen.getByRole("alert").textContent).toContain("no sign-in is waiting");
    expect(field.value).toBe(callback);
  });

  it("shows why a sign-in could not start", async () => {
    await show((request) =>
      request.type === "sign_in" ? refusal("does not support PKCE") : undefined,
    );
    await press("Sign in");
    expect(screen.getByRole("alert").textContent).toContain("does not support PKCE");
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
  });

  it("can always start again, as after a sign-in declined on that computer", async () => {
    let links = 0;
    const requests = await show((request) => {
      if (request.type !== "sign_in") return undefined;
      links += 1;
      if (links === 3) return refusal("the server took too long");
      return {
        type: "mcp_sign_in",
        sign_in: { ...link, authorization_url: `${page}${links}` },
      };
    });
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    await press("Sign in");
    await press("Start again");
    await press("Open sign-in page");
    expect(open).toHaveBeenLastCalledWith(`${page}2`, "_blank", "noopener,noreferrer");
    // One that cannot start leaves the daemon waiting for the one before.
    await press("Start again");
    expect(screen.getByRole("alert").textContent).toContain("took too long");
    await press("Open sign-in page");
    expect(open).toHaveBeenLastCalledWith(`${page}2`, "_blank", "noopener,noreferrer");
    expect(requests.filter((request) => request.type === "sign_in")).toHaveLength(3);
  });

  it("takes the link away once it ran out, and says so", async () => {
    vi.useFakeTimers();
    try {
      await show((request) =>
        request.type === "sign_in"
          ? {
              type: "mcp_sign_in",
              sign_in: { ...link, expires_at: new Date(Date.now() + 120_000).toISOString() },
            }
          : undefined,
      );
      await press("Sign in");
      await act(async () => vi.advanceTimersByTime(90_000));
      expect(screen.getByRole("button", { name: "Copy link" })).toBeTruthy();
      await act(async () => vi.advanceTimersByTime(60_000));
      expect(screen.queryByRole("button", { name: "Copy link" })).toBeNull();
      expect(screen.queryByRole("button", { name: "Open sign-in page" })).toBeNull();
      expect(screen.getByText(/This sign-in ran out/)).toBeTruthy();
      expect(screen.getByRole("button", { name: "Start again" })).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("says when the link was not copied", async () => {
    vi.stubGlobal("navigator", {
      ...navigator,
      clipboard: { writeText: () => Promise.reject(new Error("denied")) },
    });
    try {
      await show((request) => (request.type === "sign_in" ? started : undefined));
      await press("Sign in");
      await press("Copy link");
      expect(screen.getByRole("alert").textContent).toContain("could not be copied");
      expect(screen.queryByRole("button", { name: "Copied" })).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("follows a sign-in that a browser on that computer finished", async () => {
    await show((request) => (request.type === "sign_in" ? started : undefined));
    await press("Sign in");
    act(() =>
      applyMcpEvent({
        type: "mcp_server_status",
        server: "linear",
        status: "ready",
        tool_count: 4,
        message: null,
        sign_in: "signed_in",
        at: "2026-12-11T10:01:00.000Z",
      }),
    );
    expect(screen.queryByRole("button", { name: "Open sign-in page" })).toBeNull();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
  });

  it("asks before signing out", async () => {
    const requests = await show(
      (request) => (request.type === "sign_out" ? { type: "mcp_server", server } : undefined),
      { ...server, status: "ready", last_error: null, sign_in: "signed_in" },
    );
    await press("Sign out");
    expect(screen.getByText(/cannot use linear until you sign in again/)).toBeTruthy();
    // A double click ends where the button now says Confirm.
    await press("Confirm sign-out");
    expect(requests.some((request) => request.type === "sign_out")).toBe(false);
    await pauseBeforeConfirming();
    await press("Confirm sign-out");
    expect(requests).toContainEqual({ type: "sign_out", name: "linear" });
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
  });

  it("offers nothing for a server that asked for no sign-in, or an older daemon", async () => {
    const { sign_in: _, ...older } = server;
    await show(() => undefined, older);
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull();
    expect(serverStatus(older).kind).not.toBe("signIn");
    // A shared server signs in on the computer that runs it.
    expect(serverStatus({ ...server, runs_on: "orion" }).kind).toBe("unreachable");
  });
});
