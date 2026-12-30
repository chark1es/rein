import { getClient } from "@/lib/store/appStore";

/** Whether the daemon in front lists branches a page at a time (ADR-314). */
export function daemonPagesBranches(): boolean {
  return getClient().searchDetails === true;
}
