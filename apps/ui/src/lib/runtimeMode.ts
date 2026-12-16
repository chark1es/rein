import type { RuntimeMode } from "@/gen";

/** Only canonical rein modes belong in local settings and saved drafts. */
export function isRuntimeMode(value: unknown): value is RuntimeMode {
  return (
    value === "approval_required" ||
    value === "auto_accept_edits" ||
    value === "plan" ||
    value === "full_access"
  );
}
