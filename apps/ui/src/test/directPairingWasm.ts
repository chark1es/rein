/**
 * A stand-in for `rein-transport-wasm`'s `parse_pairing`, for tests that
 * cannot load the wasm module. It refuses what the real decoder refuses in
 * the cases these tests use: a missing endpoint or secret, a daemon key that
 * is not 32 bytes (64 hex digits), and a secret written in hex that is not
 * 32 bytes either (a truncated copy). Use it as the module mock:
 *
 *     vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
 *     vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => fakeTransportWasm());
 */
export function fakeParsePairing(uri: string): string {
  const params = new URL(uri).searchParams;
  const endpoint = params.get("e");
  const daemon = params.get("d") ?? "";
  const psk = params.get("p");
  // i18n-ignore-next-line: the decoder's own error, which the app never shows
  if (!endpoint || !psk) throw new Error("pairing is missing a field");
  // i18n-ignore-next-line: the decoder's own error, which the app never shows
  if (!/^[0-9a-f]{64}$/.test(daemon)) throw new Error("daemon key must be 32 bytes");
  // i18n-ignore-next-line: the decoder's own error, which the app never shows
  if (/^[0-9a-f]+$/.test(psk) && psk.length !== 64) throw new Error("psk must be 32 bytes");
  return JSON.stringify({ endpoint, daemonPublic: daemon, psk, label: null });
}

/** A valid direct pairing link for `fakeParsePairing`. */
export const DIRECT_LINK = `rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=${"ab".repeat(32)}&p=one-time`;

/** The same link with its daemon key cut short, as a bad copy or paste leaves it. */
export const TRUNCATED_DIRECT_LINK = `rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=${"ab".repeat(20)}&p=one-time`;

/**
 * Intact keys and secret, but an address the transport could never dial:
 * the Rust decoder only checks that the endpoint is not empty.
 */
export const BAD_ENDPOINT_DIRECT_LINK = `rein://pair?e=ftp%3A%2F%2F192.168.1.24%3A47800&d=${"ab".repeat(32)}&p=one-time`;

/**
 * A dialable address with a fragment (`#notes`): a WebSocket URL cannot
 * carry one, so the transport would refuse it on the first dial.
 */
export const FRAGMENT_DIRECT_LINK = `rein://pair?e=${encodeURIComponent("ws://192.168.1.24:47800/secure#notes")}&d=${"ab".repeat(32)}&p=one-time`;

export function fakeTransportWasm() {
  return {
    default: async () => undefined,
    parse_pairing: fakeParsePairing,
    generate_identity: () => "identity",
    connect: () => {
      // i18n-ignore-next-line: a test stand-in, never shown
      throw new Error("no transport in this test");
    },
  };
}
