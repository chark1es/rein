import { fileURLToPath, URL } from "node:url";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";
import { reactCompiler } from "./vite.config";

export default defineConfig({
  // jsdom tests run the components as the app ships them: compiled (ADR-215).
  // Node-environment tests are the SSR consumer, which the plugin skips.
  plugins: [react({ compiler: reactCompiler })],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts", "src/**/*.test.tsx"],
    restoreMocks: true,
    setupFiles: ["src/test/setup.ts"],
  },
});
