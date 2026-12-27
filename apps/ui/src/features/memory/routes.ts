import { goUp } from "@/lib/platform/goBack";
import { navigate } from "@/lib/store/appStore";

/** The path of one memory's detail. */
export function memoryPath(id?: string): string {
  return id ? `/memory/${encodeURIComponent(id)}` : "/memory";
}

export function openMemory(id?: string): void {
  navigate({ kind: "placeholder", surface: "memory", path: memoryPath(id) });
}

/** Back to the list from a memory's detail. */
export function closeMemory(): void {
  goUp({ kind: "placeholder", surface: "memory", path: memoryPath() });
}
