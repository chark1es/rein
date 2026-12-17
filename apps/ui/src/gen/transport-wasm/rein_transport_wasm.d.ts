/* tslint:disable */
/* eslint-disable */

/**
 * The wasm-facing transport. Construct with [`connect`], then register
 * callbacks and drive the socket events from JS.
 */
export class SecureTransport {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Adds a path the machine started advertising; returns its index. Open
     * its socket and report it through `path_open` / `path_closed`.
     */
    add_path(kind: string, endpoint: string): number;
    /**
     * Closes the session.
     */
    close(now_ms: number): void;
    /**
     * When `tick` next has work, on the same clock as `now_ms`, or
     * `undefined` once the session is closed. Read it again after every
     * call into this object and sleep until it instead of ticking on a
     * fixed timer (ADR-127).
     */
    next_deadline(now_ms: number): number | undefined;
    /**
     * Receives a final close reason.
     */
    on_closed(callback: Function): void;
    /**
     * Receives one application frame: a string for JSON, `Uint8Array` for binary.
     */
    on_frame(callback: Function): void;
    /**
     * Receives `(pathIndex, Uint8Array)` for every packet to write to a socket.
     */
    on_packet(callback: Function): void;
    /**
     * Receives `(pathIndex)` when that path's socket must be replaced by a
     * fresh one. Call `path_open` when it opens or `path_closed` if it
     * cannot; the session resumes on it with its ticket.
     */
    on_redial(callback: Function): void;
    /**
     * Receives a `TransportStatus` JSON snapshot.
     */
    on_status(callback: Function): void;
    /**
     * Receives the resume token as hex after the session is established.
     */
    on_ticket(callback: Function): void;
    /**
     * Marks a socket as closed.
     */
    path_closed(index: number, reason: string, now_ms: number): void;
    /**
     * Marks a socket as open and starts its handshake.
     */
    path_open(index: number, now_ms: number): void;
    /**
     * The relay closed this path because it is restarting (close code 1012).
     * It is re-dialed after 0–3 s instead of the usual backoff.
     */
    path_restarting(index: number, now_ms: number): void;
    /**
     * Starts the plain `Noise_IK` handshake before dialing a direct WebSocket
     * and returns message 1 so browsers can piggyback it on `/secure?hs=<hex>`
     * (ADR-178). Callers still send the returned packet on `onopen` for 2.7.0
     * daemon compatibility; newer daemons consume `?hs` on upgrade and drop
     * the single byte-identical fallback frame.
     */
    prepare_upgrade_handshake(index: number, now_ms: number): Uint8Array;
    /**
     * Feeds one binary packet received on a socket.
     */
    receive(index: number, bytes: Uint8Array | number[], now_ms: number): void;
    /**
     * Probes every ready path now and re-dials failed ones without waiting
     * for their backoff. Call on wake, app foreground or a network change.
     */
    redial_now(now_ms: number): void;
    /**
     * Stops using a path the machine no longer advertises. Close its socket;
     * its index is never used again.
     */
    remove_path(index: number, now_ms: number): void;
    /**
     * The current resume token, when the daemon has issued one.
     */
    resume_token_hex(): string;
    /**
     * Seeds a path's initial smoothed RTT from an out-of-band estimate
     * (e.g. the browser `/secure?hs=` WebSocket upgrade span, ADR-178).
     */
    seed_path_rtt(index: number, sample_ms: number): void;
    /**
     * Queues one application frame.
     */
    send(bytes: Uint8Array | number[], binary: boolean, now_ms: number): void;
    /**
     * Starts every registered path's handshake.
     */
    start(now_ms: number): void;
    /**
     * The current status as JSON.
     */
    status_json(): string;
    /**
     * Runs probes, retransmits and path selection.
     */
    tick(now_ms: number): void;
}

/**
 * Builds a transport from a JSON config.
 *
 * The config carries `sessionId`, `identity`, `daemonPublic`, optional `psk`
 * and `resumeToken`, and a non-empty `paths` array of `{kind, endpoint}`.
 */
export function connect(config_json: string): SecureTransport;

/**
 * Signs one rein-connect DPoP proof and returns the header triple as JSON.
 *
 * The canonical string is defined by `rein-connect`'s `dpop` module. Keeping
 * it here means TypeScript never constructs or signs the proof itself.
 */
export function connect_proof(identity: string, method: string, path: string, timestamp: bigint, nonce: string): string;

/**
 * Generates a fresh device identity, encoded for persistence by JS.
 */
export function generate_identity(): string;

/**
 * Returns the public halves of an encoded identity as JSON.
 *
 * rein-connect registers these keys at sign-in: `proofPublicKey` signs DPoP
 * proofs and `noisePublic` is the key the daemon allowlists. The secret half
 * never leaves wasm.
 */
export function identity_public(identity: string): string;

/**
 * The short authentication string for a typed-code pairing.
 *
 * Both arguments are 32-byte X25519 keys as hex: `client_public` is this
 * device's own key, `daemon_public` the daemon key connect handed over. The
 * daemon derives the same string natively from the keys it holds; the person
 * compares the two. Computed here so the UI only renders it.
 */
export function pairing_sas(client_public: string, daemon_public: string): string;

/**
 * Parses a pairing URI into JSON (`endpoint`, `daemonPublic`, `psk`, `label`).
 */
export function parse_pairing(uri: string): string;

/**
 * Returns the transport protocol version.
 */
export function transport_version(): number;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_securetransport_free: (a: number, b: number) => void;
    readonly connect: (a: number, b: number) => [number, number, number];
    readonly connect_proof: (a: number, b: number, c: number, d: number, e: number, f: number, g: bigint, h: number, i: number) => [number, number, number, number];
    readonly generate_identity: () => [number, number, number, number];
    readonly identity_public: (a: number, b: number) => [number, number, number, number];
    readonly pairing_sas: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly parse_pairing: (a: number, b: number) => [number, number, number, number];
    readonly securetransport_add_path: (a: number, b: number, c: number, d: number, e: number) => [number, number, number];
    readonly securetransport_close: (a: number, b: number) => void;
    readonly securetransport_next_deadline: (a: number, b: number) => [number, number];
    readonly securetransport_on_closed: (a: number, b: any) => void;
    readonly securetransport_on_frame: (a: number, b: any) => void;
    readonly securetransport_on_packet: (a: number, b: any) => void;
    readonly securetransport_on_redial: (a: number, b: any) => void;
    readonly securetransport_on_status: (a: number, b: any) => void;
    readonly securetransport_on_ticket: (a: number, b: any) => void;
    readonly securetransport_path_closed: (a: number, b: number, c: number, d: number, e: number) => [number, number];
    readonly securetransport_path_open: (a: number, b: number, c: number) => [number, number];
    readonly securetransport_path_restarting: (a: number, b: number, c: number) => [number, number];
    readonly securetransport_prepare_upgrade_handshake: (a: number, b: number, c: number) => [number, number, number];
    readonly securetransport_receive: (a: number, b: number, c: number, d: number, e: number) => [number, number];
    readonly securetransport_redial_now: (a: number, b: number) => void;
    readonly securetransport_remove_path: (a: number, b: number, c: number) => [number, number];
    readonly securetransport_resume_token_hex: (a: number) => [number, number];
    readonly securetransport_seed_path_rtt: (a: number, b: number, c: number) => [number, number];
    readonly securetransport_send: (a: number, b: number, c: number, d: number, e: number) => [number, number];
    readonly securetransport_start: (a: number, b: number) => [number, number];
    readonly securetransport_status_json: (a: number) => [number, number];
    readonly securetransport_tick: (a: number, b: number) => void;
    readonly transport_version: () => number;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
