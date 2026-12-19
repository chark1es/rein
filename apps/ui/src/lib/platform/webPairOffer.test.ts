// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";

/**
 * A browser page opened with `?pair=` (ADR-230): the page `reind` serves and
 * the hosted web app (ADR-098). Any web page, chat or email can link to
 * either with a pairing for its own computer, so the link only puts an offer
 * on Add a computer, like a tapped link on the phone. Nothing is stored and
 * the computer in use stays selected until the person's yes; a link that is
 * not a usable direct pairing makes no offer at all.
 */

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () =>
  (await import("@/test/directPairingWasm")).fakeTransportWasm(),
);

/** Every toast raised, even one that replaces the same message on screen. */
const raised = vi.hoisted(() => [] as Array<{ title: string; description: string | undefined }>);
vi.mock("@/lib/toast", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/toast")>();
  return {
    ...actual,
    pushToast: (input: { title: string; description?: string }) => {
      raised.push({ title: input.title, description: input.description });
      return 0;
    },
  };
});

const hexKey = (seed: number, length = 32) =>
  Array.from({ length }, (_, index) => ((seed + index) % 256).toString(16).padStart(2, "0")).join(
    "",
  );

const pairing = (endpoint: string, { daemon = hexKey(1), psk = hexKey(2) } = {}) =>
  `rein://pair?e=${encodeURIComponent(endpoint)}&d=${daemon}&p=${psk}`;

const PAIRING_KEYS = ["rein.secure.pairing-uri", "rein.secure.pending", "rein.secure.pin"];

type Build = {
  hosted: boolean;
  /** Where the app lives on this origin. */
  base: string;
  /** An address the build can dial: the hosted app opens only `wss://`. */
  endpoint: string;
  /** The address of the computer already paired. */
  pinned: string;
};

const BUILDS: Array<[string, Build]> = [
  [
    "the page reind serves",
    {
      hosted: false,
      base: "/",
      endpoint: "ws://192.168.1.24:47800",
      pinned: "ws://192.168.1.30:47800",
    },
  ],
  [
    "the hosted web app",
    {
      hosted: true,
      base: "/app/",
      endpoint: "wss://atlas.example.ts.net",
      pinned: "wss://orion.example.ts.net",
    },
  ],
];

let idb: FakeIndexedDb;

beforeEach(() => {
  vi.resetModules();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  window.localStorage.clear();
  window.sessionStorage.clear();
  window.history.replaceState({}, "", "/");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.doUnmock("@/features/demo/demoMode");
});

/** A fresh page load at `path`, through the real boot. */
async function boot(path: string) {
  vi.resetModules();
  window.history.replaceState({}, "", path);
  const mobile = await import("./mobile");
  await mobile.preparePlatform();
  const secrets = await import("./secrets");
  const offers = await import("./linkOffer");
  const { readBootConfig } = await import("@/lib/client/config");
  const { getState } = await import("@/lib/store/appStore");
  raised.length = 0;
  mobile.reportLaunchLinkFailures();
  mobile.reportLaunchLinkFailures();
  return {
    secrets,
    offers,
    config: readBootConfig(),
    route: getState().ui.route,
    toasts: [...raised],
    stored: () => PAIRING_KEYS.filter((key) => secrets.peekSecret(key) !== null),
  };
}

const ADD_ROUTE = { kind: "placeholder", surface: "add", path: "/add" };

describe.each(BUILDS)("%s opened with a `?pair=`", (_, build) => {
  beforeEach(() => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", build.hosted ? "1" : "");
  });

  const at = (link: string, rest = "") =>
    `${build.base}t/abc?pair=${encodeURIComponent(link)}${rest}`;

  it("offers it on Add a computer and stores nothing before a yes", async () => {
    const link = pairing(build.endpoint);
    const page = await boot(at(link, "&theme=dark"));

    // Off the address bar, every other parameter kept.
    expect(window.location.search).toBe("?theme=dark");
    expect(page.stored()).toEqual([]);
    expect(page.config).toMatchObject({ pairing: null, secure: false });
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "direct",
      raw: link,
      address: build.endpoint,
      replaces: null,
    });
    expect(page.route).toEqual(ADD_ROUTE);
    expect(page.toasts).toEqual([]);
  });

  it("keeps the computer in use: a link for another one only offers to replace it", async () => {
    const pin = JSON.stringify({
      endpoint: build.pinned,
      daemonPublic: hexKey(9),
      label: "orion",
      relay: null,
    });
    const first = await boot(build.base);
    await first.secrets.setSecret("rein.secure.pin", pin);

    // A link someone else minted for their own daemon.
    const hostile = pairing(build.endpoint, { daemon: hexKey(40) });
    const page = await boot(at(hostile));
    expect(page.secrets.peekSecret("rein.secure.pin")).toBe(pin);
    expect(page.secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(page.secrets.peekSecret("rein.secure.pending")).toBeNull();
    expect(page.config).toMatchObject({ pairing: null, secure: true });
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "direct",
      known: false,
      replaces: { endpoint: build.pinned, label: "orion" },
    });
  });

  it("stores nothing when the person says no, and a reload offers nothing", async () => {
    const page = await boot(at(pairing(build.endpoint)));
    page.offers.dismissLinkOffer();
    expect(page.stored()).toEqual([]);

    const again = await boot(`${build.base}t/abc`);
    expect(again.offers.currentLinkOffer()).toBeNull();
    expect(again.stored()).toEqual([]);
    expect(again.config).toMatchObject({ pairing: null });
  });

  it("stores the pairing for the client only on the yes", async () => {
    const link = pairing(build.endpoint);
    const page = await boot(at(link));
    const offer = page.offers.currentLinkOffer();
    expect(offer).not.toBeNull();
    const taken = page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    expect(taken).toBe(offer);
    // A second tap acts on nothing.
    expect(page.offers.takeLinkOffer(offer as NonNullable<typeof offer>)).toBeNull();

    const { applyAddInput } = await import("@/features/remote/addComputer");
    await applyAddInput({ kind: "direct", raw: (taken as NonNullable<typeof taken>).raw });
    expect(page.secrets.peekSecret("rein.secure.pairing-uri")).toBe(link);
  });

  it("takes only the first of two `?pair=` and strips both", async () => {
    const first = pairing(build.endpoint);
    const second = pairing(build.endpoint, { daemon: hexKey(40) });
    const page = await boot(at(first, `&pair=${encodeURIComponent(second)}`));
    expect(window.location.search).toBe("");
    expect(page.offers.currentLinkOffer()).toMatchObject({ raw: first });
    expect(page.stored()).toEqual([]);
  });

  it("strips every field of a link pasted unencoded, so its secret leaves no history", async () => {
    const psk = hexKey(2);
    // `?pair=rein://pair?e=…&d=…&p=…&l=…` splits into outer parameters.
    const page = await boot(
      `${build.base}t/abc?pair=rein://pair?e=${encodeURIComponent(build.endpoint)}&d=${hexKey(1)}&p=${psk}&l=atlas&theme=dark`,
    );
    expect(window.location.search).toBe("?theme=dark");
    expect(window.location.href).not.toContain(psk);
    // What is left of the link is cut off: refused, with no offer.
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.stored()).toEqual([]);
    expect(page.toasts).toHaveLength(1);
  });

  it("strips a split rein-connect link's fields too", async () => {
    await boot(
      `${build.base}t/abc?pair=rein://pair?c=${encodeURIComponent("https://relay.example")}&m=m-orion&k=${"A".repeat(43)}&a=x&theme=dark`,
    );
    expect(window.location.search).toBe("?theme=dark");
  });

  it("strips an empty `?pair=` and offers nothing", async () => {
    const page = await boot(`${build.base}t/abc?pair=&theme=dark`);
    expect(window.location.search).toBe("?theme=dark");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.toasts).toEqual([]);
  });

  it("writes nothing to the phone's launch-link record when the person answers", async () => {
    const page = await boot(at(pairing(build.endpoint)));
    const offer = page.offers.currentLinkOffer();
    expect(offer).not.toBeNull();
    page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    const again = await boot(at(pairing(build.endpoint, { daemon: hexKey(40) })));
    again.offers.dismissLinkOffer();
    expect(window.localStorage.getItem("rein.deep-links.delivered")).toBeNull();
    expect(window.sessionStorage.getItem("rein.deep-links.delivered")).toBeNull();
  });

  it("never selects one read straight from the address bar", async () => {
    window.history.replaceState({}, "", at(pairing(build.endpoint)));
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig()).toMatchObject({ pairing: null, secure: false });
  });

  it("makes no offer in the demo, which keeps no pairing", async () => {
    vi.doMock("@/features/demo/demoMode", async (importOriginal) => ({
      ...(await importOriginal<typeof import("@/features/demo/demoMode")>()),
      isDemoMode: () => true,
    }));
    const page = await boot(at(pairing(build.endpoint)));
    expect(window.location.search).toBe("");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.stored()).toEqual([]);
  });

  describe("a link that is not a usable direct pairing", () => {
    // Built at run time: secret-shaped values are never literals.
    const token = ["tok", "from", "a", "page"].join("-");
    const HOSTILE: Record<string, string> = {
      garbage: "not a pairing link",
      "a script URL": ["java", "script:alert(1)"].join(""),
      "an https page with pairing fields": `https://evil.example/pair?e=${encodeURIComponent(build.endpoint)}&d=${hexKey(1)}&p=${hexKey(2)}`,
      "a sign-in callback": `rein://callback?code=${hexKey(5, 8)}&state=${hexKey(6, 8)}`,
      "a rein-connect pairing": `rein://pair?c=${encodeURIComponent("https://evil.example")}&m=m-evil&k=${"A".repeat(43)}`,
      "a daemon link with a token": `rein://connect?daemon=${encodeURIComponent("ws://evil.example:47800/ws")}&token=${token}`,
      "a truncated daemon key": pairing(build.endpoint, { daemon: hexKey(1, 20) }),
      "a truncated secret": pairing(build.endpoint, { psk: hexKey(2, 20) }),
      "no secret": `rein://pair?e=${encodeURIComponent(build.endpoint)}&d=${hexKey(1)}`,
      "an address that cannot be dialed": pairing("ftp://192.168.1.24:47800"),
      "an address with a fragment": pairing(`${build.endpoint}/secure#notes`),
    };

    it.each(Object.entries(HOSTILE))(
      "refuses %s with no offer, nothing stored, and says so once",
      async (_, link) => {
        const callbacks = vi.fn();
        window.addEventListener("rein-oidc-callback", callbacks);
        try {
          const page = await boot(at(link, "&theme=dark"));
          expect(window.location.search).toBe("?theme=dark");
          expect(page.offers.currentLinkOffer()).toBeNull();
          expect(page.stored()).toEqual([]);
          expect(page.secrets.peekSecret("rein.token")).toBeNull();
          expect(page.secrets.peekSecret("rein.pairing")).toBeNull();
          expect(page.config).toMatchObject({ pairing: null, token: null, secure: false });
          // The page stays where the link pointed: no Add a computer.
          expect(page.route).not.toEqual(ADD_ROUTE);
          expect(page.toasts).toHaveLength(1);
          expect(page.toasts[0]).toMatchObject({ title: "Couldn't use that link" });
          // A sign-in callback smuggled in `?pair=` reaches no sign-in.
          expect(callbacks).not.toHaveBeenCalled();
          const { takeOidcCallback } = await import("./pending");
          expect(takeOidcCallback()).toBeNull();
        } finally {
          window.removeEventListener("rein-oidc-callback", callbacks);
        }
      },
    );
  });
});

describe("the page reind serves, opened with a `?pair=` and its own `?token=`", () => {
  it("keeps the token bootstrap and still only offers the pairing", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
    const token = ["boot", "token"].join("-");
    const link = pairing("ws://192.168.1.24:47800");
    const page = await boot(`/?token=${token}&pair=${encodeURIComponent(link)}`);
    expect(window.location.search).toBe("");
    expect(page.secrets.peekSecret("rein.token")).toBe(token);
    expect(page.stored()).toEqual([]);
    expect(page.config).toMatchObject({ pairing: null, secure: false, token });
    expect(page.offers.currentLinkOffer()).toMatchObject({ kind: "direct", raw: link });
  });
});
