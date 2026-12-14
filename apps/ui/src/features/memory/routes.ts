import { navigate } from "@/lib/store/appStore";

/** The path of one memory's detail. */
export function memoryPath(id?: string): string {
  return id ? `/memory/${encodeURIComponent(id)}` : "/memory";
}

export function openMemory(id?: string): void {
  navigate({ kind: "placeholder", surface: "memory", path: memoryPath(id) });
}
