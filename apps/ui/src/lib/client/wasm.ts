import initWasm from "@/gen/transport-wasm/rein_transport_wasm";

/**
 * One shared initialization promise for the Rust transport module.
 *
 * Both the Noise transport and the remote connect client need the wasm
 * instance; `initWasm` is not safe to call twice on the same module, so every
 * caller awaits this instead.
 *
 * A failed start (the `.wasm` fetch dropped on a flaky network, a phone
 * resuming offline, an OTA bundle swapped underneath) is not kept: callers
 * already waiting get that failure, and the next caller fetches again, so a
 * reconnect can succeed without reloading the page. The generated glue resets
 * its own start promise on failure, so starting it again is safe.
 */
let ready: Promise<unknown> | null = null;

export function loadTransportWasm(): Promise<unknown> {
  if (ready) return ready;
  const start = initWasm();
  ready = start;
  start.catch(() => {
    if (ready === start) ready = null;
  });
  return start;
}
