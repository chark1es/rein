/**
 * A thread row's mark while its agent is among the heaviest on a computer
 * short of memory or overloaded (ADR-140). Stays while the notice is hidden:
 * hiding the notice is not fixing the problem.
 */

import { CpuIcon, MemoryStickIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { formatNumber } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";

import { formatSize, getHostLoads, useLoadCulprit } from "./hostLoadStore";

export function RowLoadMark({ rowId }: { rowId: string }) {
  const { t } = useTranslation("sidebar");
  const front = useApp((state) => state.focus);
  const agent = useLoadCulprit(rowId, front);
  if (!agent) return null;
  // By CPU only where CPU, not memory, is what is short.
  const load = Object.values(getHostLoads()).find((entry) => entry.agents.includes(agent));
  const byCpu = load?.memory === "none" && agent.cpu_cores !== undefined;
  const label = byCpu
    ? t("load.rowCpu", { count: agent.cpu_cores, cores: formatNumber(agent.cpu_cores ?? 0) })
    : t("load.rowMemory", { size: formatSize(agent.memory_bytes) });
  const Icon = byCpu ? CpuIcon : MemoryStickIcon;
  return (
    <span className="q-row-load" role="img" aria-label={label} title={label} data-load-mark="">
      <Icon className="q-icon s12" strokeWidth={1.5} aria-hidden />
    </span>
  );
}
