/* @ts-self-types="./rein_transport_wasm.d.ts" */

/**
 * The wasm-facing transport. Construct with [`connect`], then register
 * callbacks and drive the socket events from JS.
 */
export class SecureTransport {
    static __wrap(ptr) {
        const obj = Object.create(SecureTransport.prototype);
        obj.__wbg_ptr = ptr;
        SecureTransportFinalization.register(obj, obj.__wbg_ptr, obj);
        return obj;
    }
    __destroy_into_raw() {
        const ptr = this.__wbg_ptr;
        this.__wbg_ptr = 0;
        SecureTransportFinalization.unregister(this);
        return ptr;
    }
    free() {
        const ptr = this.__destroy_into_raw();
        wasm.__wbg_securetransport_free(ptr, 0);
    }
    /**
     * Adds a path the machine started advertising; returns its index. Open
     * its socket and report it through `path_open` / `path_closed`.
     * @param {string} kind
     * @param {string} endpoint
     * @returns {number}
     */
    add_path(kind, endpoint) {
        let ptr0, len0, ptr1, len1;
        try {
            ptr0 = passStringToWasm0(kind, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len0 = WASM_VECTOR_LEN;
            ptr1 = passStringToWasm0(endpoint, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len1 = WASM_VECTOR_LEN;
        } catch (e) {
            if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
            if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
            throw e;
        }
        const ret = wasm.securetransport_add_path(this.__wbg_ptr, ptr0, len0, ptr1, len1);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return ret[0] >>> 0;
    }
    /**
     * Closes the session.
     * @param {number} now_ms
     */
    close(now_ms) {
        wasm.securetransport_close(this.__wbg_ptr, now_ms);
    }
    /**
     * When `tick` next has work, on the same clock as `now_ms`, or
     * `undefined` once the session is closed. Read it again after every
     * call into this object and sleep until it instead of ticking on a
     * fixed timer (ADR-127).
     * @param {number} now_ms
     * @returns {number | undefined}
     */
    next_deadline(now_ms) {
        const ret = wasm.securetransport_next_deadline(this.__wbg_ptr, now_ms);
        return ret[0] === 0 ? undefined : ret[1];
    }
    /**
     * Receives a final close reason.
     * @param {Function} callback
     */
    on_closed(callback) {
        wasm.securetransport_on_closed(this.__wbg_ptr, callback);
    }
    /**
     * Receives one application frame: a string for JSON, `Uint8Array` for binary.
     * @param {Function} callback
     */
    on_frame(callback) {
        wasm.securetransport_on_frame(this.__wbg_ptr, callback);
    }
    /**
     * Receives `(pathIndex, Uint8Array)` for every packet to write to a socket.
     * @param {Function} callback
     */
    on_packet(callback) {
        wasm.securetransport_on_packet(this.__wbg_ptr, callback);
    }
    /**
     * Receives `(pathIndex)` when that path's socket must be replaced by a
     * fresh one. Call `path_open` when it opens or `path_closed` if it
     * cannot; the session resumes on it with its ticket.
     * @param {Function} callback
     */
    on_redial(callback) {
        wasm.securetransport_on_redial(this.__wbg_ptr, callback);
    }
    /**
     * Receives a `TransportStatus` JSON snapshot.
     * @param {Function} callback
     */
    on_status(callback) {
        wasm.securetransport_on_status(this.__wbg_ptr, callback);
    }
    /**
     * Receives the resume token as hex after the session is established.
     * @param {Function} callback
     */
    on_ticket(callback) {
        wasm.securetransport_on_ticket(this.__wbg_ptr, callback);
    }
    /**
     * Marks a socket as closed.
     * @param {number} index
     * @param {string} reason
     * @param {number} now_ms
     */
    path_closed(index, reason, now_ms) {
        const val2 = +index;
        const val3 = +now_ms;
        const ptr0 = passStringToWasm0(reason, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.securetransport_path_closed(this.__wbg_ptr, val2, ptr0, len0, val3);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Marks a socket as open and starts its handshake.
     * @param {number} index
     * @param {number} now_ms
     */
    path_open(index, now_ms) {
        const ret = wasm.securetransport_path_open(this.__wbg_ptr, index, now_ms);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * The relay closed this path because it is restarting (close code 1012).
     * It is re-dialed after 0–3 s instead of the usual backoff.
     * @param {number} index
     * @param {number} now_ms
     */
    path_restarting(index, now_ms) {
        const ret = wasm.securetransport_path_restarting(this.__wbg_ptr, index, now_ms);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Starts the plain `Noise_IK` handshake before dialing a direct WebSocket
     * and returns message 1 so browsers can piggyback it on `/secure?hs=<hex>`
     * (ADR-178). Callers still send the returned packet on `onopen` for 2.7.0
     * daemon compatibility; newer daemons consume `?hs` on upgrade and drop
     * the single byte-identical fallback frame.
     * @param {number} index
     * @param {number} now_ms
     * @returns {Uint8Array}
     */
    prepare_upgrade_handshake(index, now_ms) {
        const ret = wasm.securetransport_prepare_upgrade_handshake(this.__wbg_ptr, index, now_ms);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return takeFromExternrefTable0(ret[0]);
    }
    /**
     * Feeds one binary packet received on a socket.
     * @param {number} index
     * @param {Uint8Array | number[]} bytes
     * @param {number} now_ms
     */
    receive(index, bytes, now_ms) {
        const val2 = +index;
        const val3 = +now_ms;
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.securetransport_receive(this.__wbg_ptr, val2, ptr0, len0, val3);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Probes every ready path now and re-dials failed ones without waiting
     * for their backoff. Call on wake, app foreground or a network change.
     * @param {number} now_ms
     */
    redial_now(now_ms) {
        wasm.securetransport_redial_now(this.__wbg_ptr, now_ms);
    }
    /**
     * Stops using a path the machine no longer advertises. Close its socket;
     * its index is never used again.
     * @param {number} index
     * @param {number} now_ms
     */
    remove_path(index, now_ms) {
        const ret = wasm.securetransport_remove_path(this.__wbg_ptr, index, now_ms);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * The current resume token, when the daemon has issued one.
     * @returns {string}
     */
    resume_token_hex() {
        let deferred1_0;
        let deferred1_1;
        try {
            const ret = wasm.securetransport_resume_token_hex(this.__wbg_ptr);
            deferred1_0 = ret[0];
            deferred1_1 = ret[1];
            return getStringFromWasm0(ret[0], ret[1]);
        } finally {
            wasm.__wbindgen_free(deferred1_0, deferred1_1, 1);
        }
    }
    /**
     * Seeds a path's initial smoothed RTT from an out-of-band estimate
     * (e.g. the browser `/secure?hs=` WebSocket upgrade span, ADR-178).
     * @param {number} index
     * @param {number} sample_ms
     */
    seed_path_rtt(index, sample_ms) {
        const ret = wasm.securetransport_seed_path_rtt(this.__wbg_ptr, index, sample_ms);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Queues one application frame.
     * @param {Uint8Array | number[]} bytes
     * @param {boolean} binary
     * @param {number} now_ms
     */
    send(bytes, binary, now_ms) {
        const val2 = +binary;
        const val3 = +now_ms;
        const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.securetransport_send(this.__wbg_ptr, ptr0, len0, val2, val3);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * Starts every registered path's handshake.
     * @param {number} now_ms
     */
    start(now_ms) {
        const ret = wasm.securetransport_start(this.__wbg_ptr, now_ms);
        if (ret[1]) {
            throw takeFromExternrefTable0(ret[0]);
        }
    }
    /**
     * The current status as JSON.
     * @returns {string}
     */
    status_json() {
        let deferred1_0;
        let deferred1_1;
        try {
            const ret = wasm.securetransport_status_json(this.__wbg_ptr);
            deferred1_0 = ret[0];
            deferred1_1 = ret[1];
            return getStringFromWasm0(ret[0], ret[1]);
        } finally {
            wasm.__wbindgen_free(deferred1_0, deferred1_1, 1);
        }
    }
    /**
     * Runs probes, retransmits and path selection.
     * @param {number} now_ms
     */
    tick(now_ms) {
        wasm.securetransport_tick(this.__wbg_ptr, now_ms);
    }
}
if (Symbol.dispose) SecureTransport.prototype[Symbol.dispose] = SecureTransport.prototype.free;

/**
 * Builds a transport from a JSON config.
 *
 * The config carries `sessionId`, `identity`, `daemonPublic`, optional `psk`
 * and `resumeToken`, and a non-empty `paths` array of `{kind, endpoint}`.
 * @param {string} config_json
 * @returns {SecureTransport}
 */
export function connect(config_json) {
    const ptr0 = passStringToWasm0(config_json, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
    const len0 = WASM_VECTOR_LEN;
    const ret = wasm.connect(ptr0, len0);
    if (ret[2]) {
        throw takeFromExternrefTable0(ret[1]);
    }
    return SecureTransport.__wrap(ret[0]);
}

/**
 * Signs one rein-connect DPoP proof and returns the header triple as JSON.
 *
 * The canonical string is defined by `rein-connect`'s `dpop` module. Keeping
 * it here means TypeScript never constructs or signs the proof itself.
 * @param {string} identity
 * @param {string} method
 * @param {string} path
 * @param {bigint} timestamp
 * @param {string} nonce
 * @returns {string}
 */
export function connect_proof(identity, method, path, timestamp, nonce) {
    let deferred7_0;
    let deferred7_1;
    try {
        const val5 = BigInt.asIntN(64, timestamp);
        let ptr0, len0, ptr1, len1, ptr2, len2, ptr3, len3;
        try {
            ptr0 = passStringToWasm0(identity, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len0 = WASM_VECTOR_LEN;
            ptr1 = passStringToWasm0(method, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len1 = WASM_VECTOR_LEN;
            ptr2 = passStringToWasm0(path, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len2 = WASM_VECTOR_LEN;
            ptr3 = passStringToWasm0(nonce, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len3 = WASM_VECTOR_LEN;
        } catch (e) {
            if (ptr3) { wasm.__wbindgen_free(ptr3, len3 * 1, 1); }
            if (ptr2) { wasm.__wbindgen_free(ptr2, len2 * 1, 1); }
            if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
            if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
            throw e;
        }
        const ret = wasm.connect_proof(ptr0, len0, ptr1, len1, ptr2, len2, val5, ptr3, len3);
        var ptr6 = ret[0];
        var len6 = ret[1];
        if (ret[3]) {
            ptr6 = 0; len6 = 0;
            throw takeFromExternrefTable0(ret[2]);
        }
        deferred7_0 = ptr6;
        deferred7_1 = len6;
        return getStringFromWasm0(ptr6, len6);
    } finally {
        wasm.__wbindgen_free(deferred7_0, deferred7_1, 1);
    }
}

/**
 * Generates a fresh device identity, encoded for persistence by JS.
 * @returns {string}
 */
export function generate_identity() {
    let deferred2_0;
    let deferred2_1;
    try {
        const ret = wasm.generate_identity();
        var ptr1 = ret[0];
        var len1 = ret[1];
        if (ret[3]) {
            ptr1 = 0; len1 = 0;
            throw takeFromExternrefTable0(ret[2]);
        }
        deferred2_0 = ptr1;
        deferred2_1 = len1;
        return getStringFromWasm0(ptr1, len1);
    } finally {
        wasm.__wbindgen_free(deferred2_0, deferred2_1, 1);
    }
}

/**
 * Returns the public halves of an encoded identity as JSON.
 *
 * rein-connect registers these keys at sign-in: `proofPublicKey` signs DPoP
 * proofs and `noisePublic` is the key the daemon allowlists. The secret half
 * never leaves wasm.
 * @param {string} identity
 * @returns {string}
 */
export function identity_public(identity) {
    let deferred3_0;
    let deferred3_1;
    try {
        const ptr0 = passStringToWasm0(identity, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.identity_public(ptr0, len0);
        var ptr2 = ret[0];
        var len2 = ret[1];
        if (ret[3]) {
            ptr2 = 0; len2 = 0;
            throw takeFromExternrefTable0(ret[2]);
        }
        deferred3_0 = ptr2;
        deferred3_1 = len2;
        return getStringFromWasm0(ptr2, len2);
    } finally {
        wasm.__wbindgen_free(deferred3_0, deferred3_1, 1);
    }
}

/**
 * The short authentication string for a typed-code pairing.
 *
 * Both arguments are 32-byte X25519 keys as hex: `client_public` is this
 * device's own key, `daemon_public` the daemon key connect handed over. The
 * daemon derives the same string natively from the keys it holds; the person
 * compares the two. Computed here so the UI only renders it.
 * @param {string} client_public
 * @param {string} daemon_public
 * @returns {string}
 */
export function pairing_sas(client_public, daemon_public) {
    let deferred4_0;
    let deferred4_1;
    try {
        let ptr0, len0, ptr1, len1;
        try {
            ptr0 = passStringToWasm0(client_public, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len0 = WASM_VECTOR_LEN;
            ptr1 = passStringToWasm0(daemon_public, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            len1 = WASM_VECTOR_LEN;
        } catch (e) {
            if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
            if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
            throw e;
        }
        const ret = wasm.pairing_sas(ptr0, len0, ptr1, len1);
        var ptr3 = ret[0];
        var len3 = ret[1];
        if (ret[3]) {
            ptr3 = 0; len3 = 0;
            throw takeFromExternrefTable0(ret[2]);
        }
        deferred4_0 = ptr3;
        deferred4_1 = len3;
        return getStringFromWasm0(ptr3, len3);
    } finally {
        wasm.__wbindgen_free(deferred4_0, deferred4_1, 1);
    }
}

/**
 * Parses a pairing URI into JSON (`endpoint`, `daemonPublic`, `psk`, `label`).
 * @param {string} uri
 * @returns {string}
 */
export function parse_pairing(uri) {
    let deferred3_0;
    let deferred3_1;
    try {
        const ptr0 = passStringToWasm0(uri, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.parse_pairing(ptr0, len0);
        var ptr2 = ret[0];
        var len2 = ret[1];
        if (ret[3]) {
            ptr2 = 0; len2 = 0;
            throw takeFromExternrefTable0(ret[2]);
        }
        deferred3_0 = ptr2;
        deferred3_1 = len2;
        return getStringFromWasm0(ptr2, len2);
    } finally {
        wasm.__wbindgen_free(deferred3_0, deferred3_1, 1);
    }
}

/**
 * Returns the transport protocol version.
 * @returns {number}
 */
export function transport_version() {
    const ret = wasm.transport_version();
    return ret >>> 0;
}
function __wbg_get_imports() {
    const import0 = {
        __proto__: null,
        __wbg_Error_208446807d0d1e30: function(arg0, arg1) {
            const ret = Error(getStringFromWasm0(arg0, arg1));
            return ret;
        },
        __wbg___wbindgen_throw_4c88d8bf264fd984: function(arg0, arg1) {
            throw new Error(getStringFromWasm0(arg0, arg1));
        },
        __wbg_call_a410eb4b59ed5965: function() { return handleError(function (arg0, arg1, arg2) {
            const ret = arg0.call(arg1, arg2);
            return ret;
        }, arguments); },
        __wbg_call_fc92fee6137d452d: function() { return handleError(function (arg0, arg1, arg2, arg3) {
            const ret = arg0.call(arg1, arg2, arg3);
            return ret;
        }, arguments); },
        __wbg_getRandomValues_2dd18d196cda08aa: function() { return handleError(function (arg0, arg1) {
            globalThis.crypto.getRandomValues(getArrayU8FromWasm0(arg0, arg1));
        }, arguments); },
        __wbg_getRandomValues_5d8c030b527203a6: function() { return handleError(function (arg0, arg1) {
            globalThis.crypto.getRandomValues(getArrayU8FromWasm0(arg0, arg1));
        }, arguments); },
        __wbg_getTime_edc91481cbc4cd78: function(arg0) {
            const ret = arg0.getTime();
            return ret;
        },
        __wbg_new_0_36d738a0c8cfac43: function() {
            const ret = new Date();
            return ret;
        },
        __wbg_new_from_slice_b8daf545a41c6aa0: function(arg0, arg1) {
            const ret = new Uint8Array(getArrayU8FromWasm0(arg0, arg1));
            return ret;
        },
        __wbindgen_generic_0000000000000001: function(arg0) {
            // Cast intrinsic for `F64 -> Externref`.
            const ret = arg0;
            return ret;
        },
        __wbindgen_generic_0000000000000002: function(arg0, arg1) {
            // Cast intrinsic for `Ref(String) -> Externref`.
            const ret = getStringFromWasm0(arg0, arg1);
            return ret;
        },
        __wbindgen_init_externref_table: function() {
            const table = wasm.__wbindgen_externrefs;
            table.set(0, undefined);
            table.set(1024, undefined);
            table.set(1025, null);
            table.set(1026, true);
            table.set(1027, false);
        },
    };
    return {
        __proto__: null,
        "./rein_transport_wasm_bg.js": import0,
    };
}

const SecureTransportFinalization = (typeof FinalizationRegistry === 'undefined')
    ? { register: () => {}, unregister: () => {} }
    : new FinalizationRegistry(ptr => wasm.__wbg_securetransport_free(ptr, 1));

function addToExternrefTable0(obj) {
    const idx = wasm.__externref_table_alloc();
    wasm.__wbindgen_externrefs.set(idx, obj);
    return idx;
}

function getArrayU8FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getUint8ArrayMemory0().subarray(ptr / 1, ptr / 1 + len);
}

function getStringFromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return decodeText(getUint8ArrayMemory0().subarray(ptr, ptr + len));
}

let cachedUint8ArrayMemory0 = null;
function getUint8ArrayMemory0() {
    if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
        cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
    }
    return cachedUint8ArrayMemory0;
}

function handleError(f, args) {
    try {
        return f.apply(this, args);
    } catch (e) {
        const idx = addToExternrefTable0(e);
        wasm.__wbindgen_exn_store(idx);
    }
}

function passArray8ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 1, 1) >>> 0;
    getUint8ArrayMemory0().set(arg, ptr / 1);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
}

function passStringToWasm0(arg, malloc, realloc) {
    if (realloc === undefined) {
        const buf = cachedTextEncoder.encode(arg);
        const ptr = malloc(buf.length, 1) >>> 0;
        getUint8ArrayMemory0().subarray(ptr, ptr + buf.length).set(buf);
        WASM_VECTOR_LEN = buf.length;
        return ptr;
    }

    let len = arg.length;
    let ptr = malloc(len, 1) >>> 0;

    const mem = getUint8ArrayMemory0();

    let offset = 0;

    for (; offset < len; offset++) {
        const code = arg.charCodeAt(offset);
        if (code > 0x7F) break;
        mem[ptr + offset] = code;
    }
    if (offset !== len) {
        if (offset !== 0) {
            arg = arg.slice(offset);
        }
        ptr = realloc(ptr, len, len = offset + arg.length * 3, 1) >>> 0;
        const view = getUint8ArrayMemory0().subarray(ptr + offset, ptr + len);
        const ret = cachedTextEncoder.encodeInto(arg, view);

        offset += ret.written;
        ptr = realloc(ptr, len, offset, 1) >>> 0;
    }

    WASM_VECTOR_LEN = offset;
    return ptr;
}

function takeFromExternrefTable0(idx) {
    const value = wasm.__wbindgen_externrefs.get(idx);
    wasm.__externref_table_dealloc(idx);
    return value;
}

let cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true });
cachedTextDecoder.decode();
const MAX_SAFARI_DECODE_BYTES = 2146435072;
let numBytesDecoded = 0;
function decodeText(bytes) {
    numBytesDecoded += bytes.length;
    if (numBytesDecoded >= MAX_SAFARI_DECODE_BYTES) {
        cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true });
        cachedTextDecoder.decode();
        numBytesDecoded = bytes.length;
    }
    return cachedTextDecoder.decode(bytes);
}

const cachedTextEncoder = new TextEncoder();

if (!('encodeInto' in cachedTextEncoder)) {
    cachedTextEncoder.encodeInto = function (arg, view) {
        const buf = cachedTextEncoder.encode(arg);
        view.set(buf);
        return {
            read: arg.length,
            written: buf.length
        };
    };
}

let WASM_VECTOR_LEN = 0;

let wasmModule, wasmInstance, wasm;
function __wbg_finalize_init(instance, module) {
    wasmInstance = instance;
    wasm = instance.exports;
    wasmModule = module;
    cachedUint8ArrayMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;
}

async function __wbg_load(module, imports) {
    if (typeof Response === 'function' && module instanceof Response) {
        if (!module.ok) {
            throw new Error(`failed to fetch Wasm: ${module.status} ${module.statusText} fetching '${module.url}'`);
        }

        if (typeof WebAssembly.instantiateStreaming === 'function') {
            try {
                return await WebAssembly.instantiateStreaming(module, imports);
            } catch (e) {
                const validResponse = expectedResponseType(module.type);

                if (validResponse && module.headers.get('Content-Type') !== 'application/wasm') {
                    console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n", e);

                } else { throw e; }
            }
        }

        const bytes = await module.arrayBuffer();
        return await WebAssembly.instantiate(bytes, imports);
    } else {
        const instance = await WebAssembly.instantiate(module, imports);

        if (instance instanceof WebAssembly.Instance) {
            return { instance, module };
        } else {
            return instance;
        }
    }

    function expectedResponseType(type) {
        switch (type) {
            case 'basic': case 'cors': case 'default': return true;
        }
        return false;
    }
}

function initSync(module) {
    if (wasm !== undefined) return wasm;


    if (module !== undefined) {
        if (Object.getPrototypeOf(module) === Object.prototype) {
            ({module} = module)
        } else {
            console.warn('using deprecated parameters for `initSync()`; pass a single object instead')
        }
    }

    const imports = __wbg_get_imports();
    if (!(module instanceof WebAssembly.Module)) {
        module = new WebAssembly.Module(module);
    }
    const instance = new WebAssembly.Instance(module, imports);
    return __wbg_finalize_init(instance, module);
}

let __wbg_init_promise;
async function __wbg_init(module_or_path) {
    if (wasm !== undefined) return wasm;
    if (__wbg_init_promise === undefined) {
        __wbg_init_promise = __wbg_init_once(module_or_path);
        __wbg_init_promise.catch(() => { __wbg_init_promise = undefined; });
    }
    return __wbg_init_promise;
}

async function __wbg_init_once(module_or_path) {

    if (module_or_path !== undefined) {
        if (Object.getPrototypeOf(module_or_path) === Object.prototype) {
            ({module_or_path} = module_or_path)
        } else {
            console.warn('using deprecated parameters for the initialization function; pass a single object instead')
        }
    }

    if (module_or_path === undefined) {
        module_or_path = new URL('rein_transport_wasm_bg.wasm', import.meta.url);
    }
    const imports = __wbg_get_imports();

    if (typeof module_or_path === 'string' || (typeof Request === 'function' && module_or_path instanceof Request) || (typeof URL === 'function' && module_or_path instanceof URL)) {
        module_or_path = fetch(module_or_path);
    }

    const { instance, module } = await __wbg_load(await module_or_path, imports);

    return __wbg_finalize_init(instance, module);
}

export { initSync, __wbg_init as default };
