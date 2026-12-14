/**
 * A thread row's mark while its agent is among the heaviest on a computer
 * short of memory or overloaded (ADR-140). Stays while the notice is hidden:
 * hiding the notice is not fixing the problem.
 */

import { CpuIcon, MemoryStickIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { formatNumber } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";

import { culpritLoad, formatSize, getHostLoads, showsCpu, useLoadCulprit } from "./hostLoadStore";

export function RowLoadMark({ rowId }: { rowId: string }) {
  const { t } = useTranslation("sidebar");
  const front = useApp((state) => state.focus);
  const agent = useLoadCulprit(rowId, front);
  if (!agent) return null;
  // The figure the computer ranked its agents by, as the notice's list shows.
  const load = culpritLoad(getHostLoads(), rowId, front);
  const byCpu = showsCpu(load, agent);
  // Ranked by memory with memory fine: the computer is overloaded and has no
  // CPU rate yet (its first sample). Say what it uses, not that memory is short.
  const label = byCpu
    ? t("load.rowCpu", { count: agent.cpu_cores, cores: formatNumber(agent.cpu_cores ?? 0) })
    : t(load?.memory === "none" ? "load.rowMemoryOverloaded" : "load.rowMemory", {
        size: formatSize(agent.memory_bytes),
      });
  const Icon = byCpu ? CpuIcon : MemoryStickIcon;
  return (
    <span className="q-row-load" role="img" aria-label={label} title={label} data-load-mark="">
      <Icon className="q-icon s12" strokeWidth={1.5} aria-hidden />
    </span>
  );
}
