/**
 * The account machines this device keeps connected, as machine sync last
 * settled them (ADR-221).
 *
 * A tapped phone alert reads it to tell a cold start (the account's machines
 * not read yet: wait for the computer) from a warm tap on a computer this
 * device does not keep (say so at once). Its own module so the store and
 * machine sync share it without either importing the other's mocks.
 */

let kept: ReadonlySet<string> | null = null;

/**
 * Records which account machines this device keeps (or already reaches
 * another way), or null while the account's machine list is not read yet.
 */
export function noteKeptAccountMachines(machineIds: ReadonlySet<string> | null): void {
  kept = machineIds;
}

/** Whether this device is known not to keep `machineId`: false until the list is read. */
export function knownNotKept(machineId: string): boolean {
  return kept !== null && !kept.has(machineId);
}
