import { ensureNamespaces, NAMESPACES } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

if (typeof window !== "undefined") installPopupStubs();
// Tests render individual screens directly without going through `lazyPanes`,
// so pre-load every English namespace once before each test file runs.
await ensureNamespaces(NAMESPACES);
