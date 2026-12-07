/**
 * Side-effect import for `main.tsx`, before every other import: a build
 * served under a sub-path keeps its storage to itself (ADR-098). It must stay
 * free of imports that read storage when they load.
 */
import { installStorageNamespace, storageNamespaceFor } from "./storageNamespace";

if (typeof window !== "undefined") {
  installStorageNamespace(window, storageNamespaceFor(import.meta.env.BASE_URL));
}
