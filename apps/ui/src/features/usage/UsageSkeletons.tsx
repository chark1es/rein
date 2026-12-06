import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";

/**
 * Placeholders for the Usage page while its first answer is on the way. Each
 * one takes the shape and size of what replaces it, so nothing jumps when the
 * numbers land. They are hidden from assistive tech and appear only after the
 * shared 180 ms wait (`q-skel-wait`), so a fast answer never flashes. The page
 * names the load once, through its own hidden status (ADR-072), rather than
 * each region saying it again.
 */

const STATS = ["tokens", "cost", "throughput", "first-token", "active", "runtime"];

export function StatsSkeleton({ phone = false }: { phone?: boolean }) {
  return (
    <div className="q-stats q-skel-wait" style={{ marginBottom: phone ? 0 : 32 }} aria-hidden>
      {(phone ? STATS.slice(0, 4) : STATS).map((key) => (
        <div className="q-stat" key={key}>
          <Skeleton className="h-2.5 w-16 rounded-sm" />
          <Skeleton className="mt-2.5 h-4.5 w-21.5 rounded-sm" />
          <Skeleton className="mt-2 h-2 w-12 rounded-sm" />
        </div>
      ))}
    </div>
  );
}

/** The legend's three entries and the plot, at the chart's own height. */
export function ChartSkeleton({ phone = false }: { phone?: boolean }) {
  return (
    <div className="q-skel-wait" aria-hidden>
      <div className="q-legend">
        {["a", "b", "c"].map((key, index) => (
          <span key={key} className="inline-flex items-center gap-1.5">
            <Skeleton className="size-2 rounded-full" />
            <Skeleton className={cn("h-2.5 rounded-sm", index === 0 ? "w-24" : "w-16")} />
          </span>
        ))}
      </div>
      <Skeleton className={cn("mt-1 rounded-sm", phone ? "h-40" : "h-56")} />
    </div>
  );
}

/** "Active vs idle": the heading, the split bar, both figures and the note. */
export function ActiveIdleSkeleton() {
  return (
    <div className="q-sec q-skel-wait" style={{ margin: 0 }} aria-hidden>
      <div className="q-sec-h">
        <Skeleton className="h-3 w-24 rounded-sm" />
      </div>
      <Skeleton className="mt-1.5 mb-2.5 h-1.5 rounded-sm" />
      <div className="flex justify-between">
        <Skeleton className="h-3 w-28 rounded-sm" />
        <Skeleton className="h-3 w-16 rounded-sm" />
      </div>
      <Skeleton className="mt-3 h-2.5 w-full rounded-sm" />
      <Skeleton className="mt-1.5 h-2.5 w-3/5 rounded-sm" />
    </div>
  );
}

const ROWS = ["a", "b", "c", "d"];

/**
 * The "By model" / "By harness" table: its header, columns and (by model)
 * the row-menu column, with a bar in place of each label and value, so the
 * widths and height match the table that replaces it.
 */
export function BreakdownSkeleton({
  phone = false,
  menu = false,
}: {
  phone?: boolean;
  /** Leave room for each row's menu, as the "By model" table has. */
  menu?: boolean;
}) {
  const bar = (width: string) => (
    <Skeleton className={cn("inline-block h-2.5 rounded-sm align-middle", width)} />
  );
  const cell = (width: string, extra = "") => (
    <td className={cn("r", extra)}>
      <Skeleton className={cn("ms-auto h-3 rounded-sm", width)} />
    </td>
  );
  return (
    <div className="q-sec q-skel-wait" aria-hidden>
      {phone ? null : (
        <div className="q-sec-h">
          <Skeleton className="h-3 w-20 rounded-sm" />
        </div>
      )}
      <table className={cn("q-tbl q-usage-tbl", menu && "has-menu")}>
        <thead>
          <tr>
            <th>{bar("w-12")}</th>
            <th className="r">{bar("w-12")}</th>
            <th className="r">{bar("w-8")}</th>
            <th className="r opt">{bar("w-8")}</th>
            <th className="r opt">{bar("w-8")}</th>
            <th className="r">{bar("w-8")}</th>
            <th className="r opt">{bar("w-10")}</th>
            {menu ? <th className="q-usage-act" /> : null}
          </tr>
        </thead>
        <tbody>
          {ROWS.map((key, index) => (
            <tr key={key}>
              <td>
                <span className="q-usage-name">
                  <Skeleton className={cn("h-3 rounded-sm", index % 2 ? "w-28" : "w-40")} />
                  <Skeleton className="h-0.5 max-w-60 rounded-sm" />
                </span>
              </td>
              {cell("w-12")}
              {cell("w-12")}
              {cell("w-8", "opt")}
              {cell("w-10", "opt")}
              {cell("w-6")}
              {cell("w-10", "opt")}
              {menu ? (
                <td className="q-usage-act">
                  <span className="inline-block size-6" />
                </td>
              ) : null}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** Limit hits: two rows of name and status, then the reset line. */
export function LimitsSkeleton() {
  return (
    <div className="q-list q-skel-wait" aria-hidden>
      {["a", "b"].map((key) => (
        <div className="q-li" key={key} style={{ display: "block", padding: "10px 0" }}>
          <div className="mb-2 flex justify-between">
            <Skeleton className="h-3 w-48 rounded-sm" />
            <Skeleton className="h-3 w-14 rounded-sm" />
          </div>
          <Skeleton className="h-2.5 w-40 rounded-sm" />
        </div>
      ))}
    </div>
  );
}

/** The reset history table's heading and three rows. */
export function ResetsSkeleton() {
  return (
    <div className="q-sec q-skel-wait mt-6" aria-hidden>
      <div className="q-sec-h">
        <Skeleton className="h-3 w-28 rounded-sm" />
      </div>
      <div className="grid gap-3 pt-1">
        {["a", "b", "c"].map((key) => (
          <div key={key} className="flex items-center gap-6">
            <Skeleton className="h-3 w-28 rounded-sm" />
            <Skeleton className="h-3 w-20 rounded-sm" />
            <Skeleton className="h-3 w-24 rounded-sm" />
            <Skeleton className="h-3 w-28 rounded-sm" />
          </div>
        ))}
      </div>
    </div>
  );
}
