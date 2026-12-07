import type { MachineSummary } from "@/gen";

/**
 * Whether rein-connect vouches for this computer to the account's devices
 * (ADR-097): they reach it without a code, so the desktop needs to offer no
 * pairing code for a phone.
 *
 * Only the relay can say so, and it does only once the computer's daemon has
 * said it admits devices the account vouches for. An older relay omits the
 * word and an older daemon gets `false`; both keep the code, and so does a
 * computer this app cannot name yet.
 */
export function vouchedForByAccount(
  machines: readonly MachineSummary[],
  machineId: string | null | undefined,
): boolean {
  if (!machineId) return false;
  return machines.some((machine) => machine.id === machineId && machine.account_trusted === true);
}
