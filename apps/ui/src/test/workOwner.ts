import { noteLiveIdentity, savedThreadsEpoch } from "@/lib/store/cache/instance";
import { noteWorkOwner, type WorkOwner } from "@/lib/store/cache/keptWork";

/**
 * Stands in for the app store at a computer's hello: whose IDE work a view of
 * it keeps from then on. `modules` are another window's copies.
 */
export function reachDaemon(
  hostKey: string,
  target: string | null = null,
  key: string = target?.startsWith("machine:") ? target : "local",
  modules = { noteLiveIdentity, savedThreadsEpoch, noteWorkOwner },
): WorkOwner {
  const scope = { target, hostKey };
  modules.noteLiveIdentity(scope);
  const epoch = modules.savedThreadsEpoch(scope);
  const owner = { ...scope, stillWanted: () => epoch === modules.savedThreadsEpoch(scope) };
  modules.noteWorkOwner(key, owner);
  return owner;
}
