// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { reachDaemon } from "@/test/workOwner";

/**
 * What ends with an account, when several windows share one storage (ADR-321): a
 * window whose session ends late leaves alone what the next account stored.
 */
vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: toast,
  navigate: () => undefined,
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "offline" } }),
  restartConnection: () => undefined,
}));
const reload = vi.hoisted(() => vi.fn());
const toast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/platform/staleChunks", async (original) => ({
  ...(await original<typeof import("@/lib/platform/staleChunks")>()),
  reloadPage: reload,
}));
vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
const keys = vi.hoisted(() => ({ made: 0 }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  generate_identity: () => {
    keys.made += 1;
    return `identity-${keys.made}`;
  },
  identity_public: () => JSON.stringify({ proofPublicKey: "proof", noisePublic: "noise" }),
  connect_proof: () => JSON.stringify({ proof: "p", timestamp: 1, nonce: "n" }),
}));

const RELAY = "https://connect.example";
const TRAY = "rein.attachments.v1.thread%3Ahost_b%1Fth_1";
const session = (who: string) => ({
  tokens: {
    access_token: `${who}-access`,
    refresh_token: `${who}-refresh`,
    expires_in: 3_600,
    token_type: "Bearer",
  },
  user: { id: `user_${who}`, email: null, display_name: who, avatar_url: null },
  device: { id: `device_${who}`, name: "browser", kind: "web" },
});

let idb: FakeIndexedDb;
/** What rein-connect says to the first account's requests, once it ended. */
let refusal: string | null;
/** Who the next approved code signs in. */
let approved: string;

/** A window of the app: its own copy of the modules over the storage all of them share. */
async function openWindow() {
  vi.resetModules();
  const work = await import("@/lib/store/cache/keptWork");
  const window = {
    ...work,
    ...(await import("@/lib/store/cache/instance")),
    ...(await import("./connect")),
    ...(await import("./session")),
    ...(await import("./remoteStore")),
    ...(await import("./savedMachines")),
    ...(await import("./active")),
    ...(await import("./sessionTickets")),
    ...(await import("@/lib/platform/secrets")),
    ...(await import("@/lib/client/secure")),
    ...(await import("@/lib/searchHistory")),
    ...(await import("@/features/voice/dictationStore")),
    drafts: (await import("@/lib/drafts")).drafts,
    edits: work.createKeptWork<string>("test", {
      maxChars: 1_000,
      sizeOf: (text) => text.length,
      split: (text) => ({ about: "a.ts", text, more: null, origin: null }),
      join: ({ text }) => text,
    }),
  };
  await window.prepareSecrets();
  return window;
}
type Window = Awaited<ReturnType<typeof openWindow>>;

/** Signs `who` in as the web app does with a code, which loads no page again. */
async function signIn(window: Window, who: string): Promise<void> {
  approved = who;
  await window.signInWithDeviceCode("orbit");
  await vi.waitFor(() => expect(window.getRemoteState().user?.id).toBe(`user_${who}`), {
    timeout: 5_000,
  });
}

/** A window signed in as `who`, with something of that account in memory. */
async function signedIn(who: string): Promise<Window> {
  const window = await openWindow();
  await window.ensureDeviceIdentity();
  const { tokens, user, device } = session(who);
  await window.writeCredentials({
    connectUrl: RELAY,
    tokens,
    user,
    device,
    expires_at: Date.now() + 3_600_000,
  } as never);
  await window.loadConnectClient();
  window.remoteStore.setState({
    ...window.getRemoteState(),
    phase: "signed_in",
    connectUrl: RELAY,
    user,
    device,
  } as never);
  window.keepFailedRecording(new Blob(["audio"]), "host/thread");
  window.keepTicketFor("m_shared");
  window.rememberSecret(window.remoteSessionKey("m_shared"), `${who}'s ticket`);
  return window;
}

/** One of everything a window stores for its account. */
async function store(window: Window, who: string): Promise<void> {
  const descriptor = {
    connectUrl: RELAY,
    machineId: `m_${who}`,
    machineName: `${who}'s computer`,
    daemonNoiseKey: `key_${who}`,
    addresses: [],
    online: true,
    relay: true,
  };
  window.saveMachines({ userId: `user_${who}`, deviceId: `device_${who}`, connectUrl: RELAY }, [
    { descriptor, accountTrusted: true },
  ]);
  window.writeActiveRemote(descriptor);
  window.drafts.writeThreadDraft(`host_${who}`, "th_1", `${who}'s draft`);
  window.drafts.flush();
  localStorage.setItem(
    TRAY,
    JSON.stringify({
      updatedAt: Date.now(),
      items: [
        {
          key: "att",
          name: "a.png",
          mime: "image/png",
          size: 3,
          blob: { id: "ab".repeat(32), name: "a.png", mime: "image/png", size: 3 },
          data: "AQID",
        },
      ],
    }),
  );
  localStorage.setItem("rein.push.deviceAlerts", "1");
  localStorage.setItem("rein.push.lastRegistration", JSON.stringify({ fingerprint: who, at: 1 }));
  window.rememberSearch(`${who}'s search`);
  window.keepTicketFor("m_shared");
  await window.setSecret(window.remoteSessionKey("m_shared"), `${who}'s ticket`);

  const owner = reachDaemon(`journal:${who}`, `machine:m_${who}`, undefined, window);
  await window.edits.list(owner, []);
  window.edits.write(owner, ["a.ts"], `${who}'s edit`);
  await window.edits.flush();
  const pass = window.reachSaved(`machine:m_${who}`, `journal:${who}`);
  if (!pass) throw new Error("nothing may be saved");
  await window.savedThreads()?.saveHost(
    `machine:m_${who}`,
    {
      hostKey: `journal:${who}`,
      journalId: `jrn_${who}`,
      machineId: null,
      cursor: 7,
      threads: [],
      threadSeqs: {},
      hosts: [],
      localHostId: null,
    },
    pass,
  );
}

/** What is stored, as a window opened now finds it. */
async function stored() {
  const window = await openWindow();
  const { "rein.secrets.order": _order, ...local } = { ...localStorage } as Record<string, string>;
  return {
    local,
    account: (await window.loadConnectClient())?.user.id,
    identity: await window.ensureDeviceIdentity(),
    ticket: window.peekSecret(window.remoteSessionKey("m_shared")),
    edits: [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text),
    threads: (await window.savedThreads()?.loadHost("journal:b"))?.hostKey,
  };
}

/** rein-connect ends the first account's session, and that window asks something. */
async function endsBy(window: Window, how: "refused" | "revoked" | "signOut"): Promise<void> {
  if (how === "signOut") await window.signOut();
  else {
    refusal = how === "refused" ? "invalid_grant" : "device_revoked";
    await window.refresh();
  }
  await vi.waitFor(() => expect(window.getRemoteState()).toMatchObject({ user: null }));
}

/** Nothing of its account is left in the window itself. */
async function expectEmpty(window: Window): Promise<void> {
  expect(window.getRemoteState()).toMatchObject({ phase: "signed_out", machines: [] });
  expect(window.failedRecordingScope()).toBeNull();
  expect(window.peekSecret(window.remoteSessionKey("m_shared"))).toBeNull();
  // Nor does it go on as the account that is signed in by now.
  expect(await window.loadConnectClient()).toBeNull();
  expect(window.readActiveRemote()).toBeNull();
  expect(window.readSearchHistory()).toEqual([]);
}

beforeEach(() => {
  localStorage.clear();
  keys.made = 0;
  reload.mockClear();
  refusal = null;
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  const answer = (status: number, body: unknown) =>
    new Response(status === 204 ? null : JSON.stringify(body), { status });
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    const { pathname } = new URL(url);
    if (pathname === "/v1/auth/device/start") {
      return answer(200, {
        grant_id: "grant",
        user_code: "ABCD-EFGH",
        verification_uri: `${RELAY}/device`,
        verification_uri_complete: null,
        expires_in: 600,
        interval: 1,
      });
    }
    if (pathname === "/v1/auth/device/poll") {
      return answer(200, { status: "approved", ...session(approved) });
    }
    const bearer = new Headers(init.headers).get("authorization") ?? "";
    const isFirst = bearer.includes("a-access") || String(init.body).includes("a-refresh");
    if (isFirst && refusal) return answer(401, { code: refusal, message: "over", hint: null });
    if (pathname === "/v1/auth/logout") return answer(204, null);
    return answer(500, { code: "internal", message: "not now", hint: null });
  });
});
afterEach(() => {
  vi.unstubAllGlobals();
});

describe("a window whose session ends after somebody else signed in", { timeout: 20_000 }, () => {
  it.each([
    ["rein-connect refuses it", "refused"],
    ["its device was revoked", "revoked"],
    ["the person signs out there", "signOut"],
  ] as const)("leaves what the next account stored alone when %s", async (_how, how) => {
    const one = await signedIn("a");
    const two = await openWindow();
    await two.loadConnectClient();
    await two.signOut();
    await signIn(two, "b");
    await store(two, "b");
    // It ended the session itself, so it knows what is stored.
    expect(reload).not.toHaveBeenCalled();
    const before = await stored();
    expect(before).toMatchObject({
      account: "user_b",
      identity: "identity-1",
      ticket: "b's ticket",
      edits: ["b's edit"],
      threads: "journal:b",
    });

    await endsBy(one, how);
    await expectEmpty(one);
    const after = await stored();
    expect(after).toEqual({ ...before, local: expect.objectContaining(before.local) });
    expect(two.signedOutElsewhere()).toBe(false);
  });

  it("removes no computer of the next account's by halves, and offers to load the window again", async () => {
    const one = await signedIn("a");
    const two = await openWindow();
    await two.loadConnectClient();
    await two.signOut();
    await signIn(two, "b");
    await store(two, "b");
    const before = await stored();

    toast.mockClear();
    one.removeMachine("m_b");
    expect(toast).toHaveBeenCalledTimes(1);
    const asked = toast.mock.calls[0]?.[0] as { title: string; action: { onClick: () => void } };
    expect(asked.title).toBe("Reload this window first");
    expect(await stored()).toEqual({ ...before, local: expect.objectContaining(before.local) });
    expect(reload).not.toHaveBeenCalled();
    asked.action.onClick();
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("does so too when the other one signed in over it, without a sign-out", async () => {
    // Opened while nobody was signed in, so it never held the first account.
    const two = await openWindow();
    const one = await signedIn("a");
    await store(one, "a");
    await signIn(two, "b");
    // The first account ended there: nothing it stored is left for the next one.
    await vi.waitFor(() =>
      expect(idb.rows("rein-kept-work", "work")?.size ?? 0, "edits left").toBe(0),
    );
    expect(two.savedMachineIds()).toEqual([]);
    expect(two.readActiveRemote()).toBeNull();
    await store(two, "b");
    const before = await stored();
    expect(before).toMatchObject({ account: "user_b", ticket: "b's ticket", edits: ["b's edit"] });

    await endsBy(one, "refused");
    await expectEmpty(one);
    const after = await stored();
    expect(after).toEqual({ ...before, local: expect.objectContaining(before.local) });
  });

  it("stores for an account again once somebody signs in there and the page is loaded anew", async () => {
    const one = await signedIn("a");
    // It knows the databases as they were for the first account.
    await store(one, "a");
    const two = await openWindow();
    await two.loadConnectClient();
    await two.signOut();
    await endsBy(one, "refused");
    expect(one.signedOutElsewhere()).toBe(true);

    await signIn(one, "b");
    expect(one.signedOutElsewhere()).toBe(false);
    await vi.waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
    // Until then, or where the person stays on the page, nothing counts as kept.
    const owner = reachDaemon("journal:b", "machine:m_b", undefined, one);
    one.edits.write(owner, ["a.ts"], "typed before the reload");
    await one.edits.flush();
    expect(one.edits.holds(owner, ["a.ts"])).toBe(false);
    expect((await stored()).edits).toEqual([]);

    const again = await openWindow();
    await again.loadConnectClient();
    await store(again, "b");
    expect(await stored()).toMatchObject({
      account: "user_b",
      edits: ["b's edit"],
      threads: "journal:b",
    });
  });

  it("still clears everything when the storage is its own", async () => {
    const one = await signedIn("a");
    await store(one, "a");
    await endsBy(one, "refused");
    await expectEmpty(one);
    await vi.waitFor(() => expect(idb.rows("rein-kept-work", "work")?.size ?? 0).toBe(0));
    expect(await stored()).toMatchObject({ account: undefined, ticket: null, edits: [] });
    expect(one.savedMachineIds()).toEqual([]);
    expect(localStorage.getItem("rein.push.lastRegistration")).toBeNull();
    // The words of a draft stay, as ever; the bytes of its file do not.
    expect(localStorage.getItem(TRAY)).not.toContain("AQID");
  });
});
