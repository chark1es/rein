/**
 * The MCP App frame's English, loaded with its chunk rather than at startup
 * (ADR-149). Other languages load with their catalogues as usual.
 */
import { addEnglishCatalogue } from "@/lib/i18n";
import en from "@/lib/i18n/locales/en/mcpApps.json";

addEnglishCatalogue("mcpApps", en);
