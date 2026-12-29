import { Loader2Icon } from "lucide-react";

import { cn } from "@/lib/utils";

/**
 * The one mark for something that is working (ADR-299). It is the size of the
 * icon it stands in for (14 px unless `className` gives another), so the label
 * beside it stays put, and it is still under reduced motion (`.q-spin`).
 */
export function BusyIcon({ className = "s14" }: { className?: string }) {
  return <Loader2Icon className={cn("q-icon q-spin", className)} strokeWidth={1.5} aria-hidden />;
}
