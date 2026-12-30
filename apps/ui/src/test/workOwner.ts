import { noteLiveIdentity, signedOutElsewhere } from "@/lib/store/cache/instance";
import { noteWorkOwner, type WorkOwner } from "@/lib/store/cache/keptWork";

/**
 * Stands in for the app store at a computer's hello: whose IDE work a view of
 * it keeps from then on. `modules` are another window's copies.
 */
export function reachDaemon(
  hostKey: string,
  target = "local",
  key: string = target.startsWith("machine:") ? target : "local",
  modules = { noteLiveIdentity, signedOutElsewhere, noteWorkOwner },
): WorkOwner {
  modules.noteLiveIdentity({ hostKey, target });
  const owner = modules.noteWorkOwner(key, { hostKey, target }, modules.signedOutElsewhere);
  // Nothing is kept for a computer over SSH; its view has no owner.
  return owner ?? { hostKey, target, stillWanted: () => false };
}
