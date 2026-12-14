/**
 * Renaming a computer (ADR-141).
 *
 * The computer's daemon owns its name. A rename goes to the daemon while this
 * device is connected to it, and the daemon tells every connected device and
 * rein-connect. A computer out of reach is renamed on rein-connect instead,
 * and takes the name when it next connects. The rules for a name are the
 * daemon's (`normalize_computer_name`), so the dialog never sends one the
 * computer would refuse.
 */
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import {
  type AppState,
  clientFor,
  getState as getAppState,
  noteComputerName,
  pushToast,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { CONNECT_ERROR_NO_CODE } from "./connect";
import { connectionOf, keyForMachine } from "./machineStatus";
import { remoteErrorText, toRemoteError } from "./remoteError";
import { getRemoteState, renameMachineOnRelay } from "./remoteStore";

/** The longest name a computer may have, in characters (the daemon's rule). */
export const COMPUTER_NAME_MAX = 64;

/**
 * The most UTF-8 bytes a computer's name may take (the daemon's rule):
 * rein-connect keeps a device's name in 120 bytes, so 40 characters of
 * Chinese or Japanese.
 */
export const COMPUTER_NAME_MAX_BYTES = 120;

/** How many three-byte characters (Chinese, Japanese, Korean) fit. */
export const COMPUTER_NAME_MAX_WIDE = COMPUTER_NAME_MAX_BYTES / 3;

export type ComputerNameCheck =
  | { ok: true; name: string | null }
  | { ok: false; reason: "tooLong" | "lineBreak" };

/**
 * Checks a typed name with the daemon's rules (`normalize_computer_name`):
 * trimmed, empty means the host name (`null`), at most
 * {@link COMPUTER_NAME_MAX} characters and {@link COMPUTER_NAME_MAX_BYTES}
 * bytes, no control characters.
 */
export function checkComputerName(raw: string): ComputerNameCheck {
  const name = raw.trim();
  if (name === "") return { ok: true, name: null };
  // biome-ignore lint/suspicious/noControlCharactersInRegex: control characters are what is refused.
  if (/[\u0000-\u001f\u007f-\u009f]/u.test(name)) return { ok: false, reason: "lineBreak" };
  if (
    [...name].length > COMPUTER_NAME_MAX ||
    new TextEncoder().encode(name).length > COMPUTER_NAME_MAX_BYTES
  ) {
    return { ok: false, reason: "tooLong" };
  }
  return { ok: true, name };
}

/** Which computer: its key while connected here, its account machine id. */
export type ComputerRef = { key: MachineKey | null; machineId: string | null };

/** The key an account machine is connected under here, or `null`. */
export function connectedKeyFor(
  machineId: string,
  app: AppState = getAppState(),
): MachineKey | null {
  const key = keyForMachine(app, machineId);
  return connectionOf(app, key) !== null ? key : null;
}

/**
 * Why a rename goes through rein-connect, which decides what the dialog says
 * will happen:
 *
 * - `elsewhere`: the computer is online, but not connected here. It takes
 *   the name at once, and every device shows it.
 * - `olderComputer`: it is connected here but runs a rein that can't rename
 *   itself. Other devices show the name; the computer itself doesn't know it.
 * - `offline`: it is out of reach and takes the name when it next connects.
 */
export type RelayRenameWhy = "elsewhere" | "olderComputer" | "offline";

/** Where a rename goes, or why it can't be made now. */
export type RenameRoute =
  | { kind: "daemon"; key: MachineKey; client: ReinClient }
  | { kind: "relay"; machineId: string; why: RelayRenameWhy }
  | { kind: "none"; why: "olderComputer" | "unreachable" };

/** Whether rein-connect says an account machine is online now. */
export function machineOnlineOnRelay(machineId: string | null): boolean {
  if (!machineId) return false;
  return getRemoteState().machines.some((machine) => machine.id === machineId && machine.online);
}

/**
 * Where a rename of `ref` goes: the computer itself while it is connected and
 * renames itself, else rein-connect while this device is signed in, else
 * nowhere. `relayOnline` is whether rein-connect has the computer online.
 */
export function renameRoute(
  ref: ComputerRef,
  app: AppState = getAppState(),
  signedIn: boolean = getRemoteState().user !== null,
  clientOf: (key: MachineKey) => ReinClient | null = clientFor,
  relayOnline: boolean = machineOnlineOnRelay(ref.machineId),
): RenameRoute {
  const info = ref.key === null ? undefined : app.machines[ref.key];
  const online = ref.key !== null && connectionOf(app, ref.key)?.status === "online";
  const client = ref.key === null ? null : clientOf(ref.key);
  if (ref.key !== null && online && client && info?.renameable) {
    return { kind: "daemon", key: ref.key, client };
  }
  if (ref.machineId && signedIn) {
    const why: RelayRenameWhy =
      online && !info?.renameable
        ? "olderComputer"
        : online || relayOnline
          ? "elsewhere"
          : "offline";
    return { kind: "relay", machineId: ref.machineId, why };
  }
  return { kind: "none", why: online && !info?.renameable ? "olderComputer" : "unreachable" };
}

/**
 * Whether rein-connect answered as one older than computer names does: no
 * such route (404 or 405) and no error code of its own. The connect client
 * gives such a bare status {@link CONNECT_ERROR_NO_CODE}; a current
 * rein-connect's 404 says `machine_not_found`.
 */
export function isOlderRelayAnswer(error: unknown): boolean {
  const { status, code } = (error ?? {}) as { status?: number; code?: string };
  return (status === 404 || status === 405) && (!code || code === CONNECT_ERROR_NO_CODE);
}

/**
 * Renames a computer, or says why it couldn't. `raw` is what the person
 * typed; an empty name gives the computer its host name. Resolves whether it
 * was renamed. `route` is where it goes, {@link renameRoute} unless given.
 */
export async function renameComputer(
  ref: ComputerRef,
  raw: string,
  current: string,
  route: RenameRoute = renameRoute(ref),
): Promise<boolean> {
  const check = checkComputerName(raw);
  if (!check.ok) return false;
  const failed = (description: string) => {
    pushToast({
      variant: "error",
      title: i18n.t("settings:hosts.rename.failed", { name: current }),
      description,
    });
    return false;
  };
  try {
    if (route.kind === "daemon") {
      try {
        const answer = await route.client.request({ type: "set_computer_name", name: check.name });
        noteComputerName(route.key, answer.name);
        return true;
      } catch (error) {
        // A device the computer holds without `admin` or the account may not
        // rename it there (ADR-141); an app of the account still may through
        // rein-connect, which tells the computer at once.
        const refused = error instanceof ReinRequestError && error.proto.code === "forbidden";
        if (!refused || !ref.machineId || getRemoteState().user === null) throw error;
        await renameMachineOnRelay(ref.machineId, check.name);
        return true;
      }
    }
    if (route.kind === "relay") {
      await renameMachineOnRelay(route.machineId, check.name);
      return true;
    }
    return failed(i18n.t(`settings:hosts.rename.${route.why}`, { name: current }));
  } catch (error) {
    if (error instanceof ReinRequestError) return failed(error.proto.message);
    // A rein-connect older than computer names has no such route.
    if (isOlderRelayAnswer(error)) return failed(i18n.t("settings:hosts.rename.olderRelay"));
    return failed(remoteErrorText(toRemoteError(error)));
  }
}
