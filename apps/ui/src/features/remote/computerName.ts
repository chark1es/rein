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
import { connectionOf, keyForMachine } from "./machineStatus";
import { remoteErrorText, toRemoteError } from "./remoteError";
import { getRemoteState, renameMachineOnRelay } from "./remoteStore";

/** The longest name a computer may have, in characters (the daemon's rule). */
export const COMPUTER_NAME_MAX = 64;

export type ComputerNameCheck =
  | { ok: true; name: string | null }
  | { ok: false; reason: "tooLong" | "lineBreak" };

/**
 * Checks a typed name with the daemon's rules: trimmed, empty means the host
 * name (`null`), at most {@link COMPUTER_NAME_MAX} characters and no control
 * characters.
 */
export function checkComputerName(raw: string): ComputerNameCheck {
  const name = raw.trim();
  if (name === "") return { ok: true, name: null };
  // biome-ignore lint/suspicious/noControlCharactersInRegex: control characters are what is refused.
  if (/[\u0000-\u001f\u007f-\u009f]/u.test(name)) return { ok: false, reason: "lineBreak" };
  if ([...name].length > COMPUTER_NAME_MAX) return { ok: false, reason: "tooLong" };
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

/** Where a rename goes, or why it can't be made now. */
export type RenameRoute =
  | { kind: "daemon"; key: MachineKey; client: ReinClient }
  | { kind: "relay"; machineId: string }
  | { kind: "none"; why: "olderComputer" | "unreachable" };

/**
 * Where a rename of `ref` goes: the computer itself while it is connected and
 * renames itself, else rein-connect while this device is signed in, else
 * nowhere.
 */
export function renameRoute(
  ref: ComputerRef,
  app: AppState = getAppState(),
  signedIn: boolean = getRemoteState().user !== null,
  clientOf: (key: MachineKey) => ReinClient | null = clientFor,
): RenameRoute {
  const info = ref.key === null ? undefined : app.machines[ref.key];
  const online = ref.key !== null && connectionOf(app, ref.key)?.status === "online";
  const client = ref.key === null ? null : clientOf(ref.key);
  if (ref.key !== null && online && client && info?.renameable) {
    return { kind: "daemon", key: ref.key, client };
  }
  if (ref.machineId && signedIn) return { kind: "relay", machineId: ref.machineId };
  return { kind: "none", why: online && !info?.renameable ? "olderComputer" : "unreachable" };
}

/**
 * Renames a computer, or says why it couldn't. `raw` is what the person
 * typed; an empty name gives the computer its host name. Resolves whether it
 * was renamed.
 */
export async function renameComputer(
  ref: ComputerRef,
  raw: string,
  current: string,
): Promise<boolean> {
  const check = checkComputerName(raw);
  if (!check.ok) return false;
  const route = renameRoute(ref);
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
      const answer = await route.client.request({ type: "set_computer_name", name: check.name });
      noteComputerName(route.key, answer.name);
      return true;
    }
    if (route.kind === "relay") {
      await renameMachineOnRelay(route.machineId, check.name);
      return true;
    }
    return failed(i18n.t(`settings:hosts.rename.${route.why}`, { name: current }));
  } catch (error) {
    if (error instanceof ReinRequestError) return failed(error.proto.message);
    const status = (error as { status?: number; code?: string } | null)?.status;
    const code = (error as { code?: string } | null)?.code;
    // A rein-connect older than computer names has no such route.
    if ((status === 404 || status === 405) && !code) {
      return failed(i18n.t("settings:hosts.rename.olderRelay"));
    }
    return failed(remoteErrorText(toRemoteError(error)));
  }
}
