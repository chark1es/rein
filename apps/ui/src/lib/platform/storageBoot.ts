/**
 * Side-effect import for `main.tsx`, before every other import: storage is
 * memory-backed where the browser refuses it (the sandboxed demo's opaque
 * origin), and a build served under a sub-path keeps its keys to itself
 * (ADR-098). It must stay free of imports that read storage when they load.
 */
import {
  installMemoryStorage,
  installStorageNamespace,
  storageNamespaceFor,
} from "./storageNamespace";

if (typeof window !== "undefined" && !installMemoryStorage(window)) {
  installStorageNamespace(window, storageNamespaceFor(import.meta.env.BASE_URL));
}
