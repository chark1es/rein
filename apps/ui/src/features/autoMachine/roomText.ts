import type { TFunction } from "i18next";
import { formatNumber } from "@/lib/i18n";
import type { MachineKey } from "@/lib/store/machines";
import { formatSize } from "../hostLoad/hostLoadStore";
import { capacityOf } from "./capacityStore";
import { warningOf } from "./choose";
import { freeCores } from "./pick";

/** A connected computer's room in a few words, for a menu row or a setting. */
export function roomText(machine: MachineKey, t: TFunction<"dialogs">): string {
  const warning = warningOf(machine);
  if (warning === "severe") return t("newThread.auto.full");
  if (warning === "elevated") return t("newThread.auto.short");
  const capacity = capacityOf(machine);
  if (capacity === null) return t("newThread.auto.unknown");
  const memory =
    capacity.memory_available_bytes === undefined
      ? null
      : formatSize(capacity.memory_available_bytes);
  const cores = freeCores(capacity);
  const cpu =
    cores === null || !capacity.cpu_cores
      ? null
      : formatNumber(cores / capacity.cpu_cores, { style: "percent", maximumFractionDigits: 0 });
  if (memory !== null && cpu !== null) return t("newThread.auto.room", { memory, cpu });
  if (memory !== null) return t("newThread.auto.memory", { memory });
  if (cpu !== null) return t("newThread.auto.cpu", { cpu });
  return t("newThread.auto.unknown");
}
