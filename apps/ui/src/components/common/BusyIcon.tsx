import { Loader2Icon } from "lucide-react";

import { cn } from "@/lib/utils";

/**
 * The one mark for a control that is working. It is the size of the icon it
 * stands in for (14 px unless `className` says otherwise), so the label beside
 * it stays put, and it is still under reduced motion (`.q-spin`).
 */
export function BusyIcon({ className }: { className?: string }) {
  return (
    <Loader2Icon className={cn("q-icon s14 q-spin", className)} strokeWidth={1.5} aria-hidden />
  );
}
