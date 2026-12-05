import { readFileSync } from "node:fs";
import { fileURLToPath, URL } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")) as {
  version: string;
};

const page = (path: string) => fileURLToPath(new URL(path, import.meta.url));

export default defineConfig({
  plugins: [react(), tailwindcss()],
  define: {
    // The release the site falls back to when GitHub's API is unreachable.
    __REIN_VERSION__: JSON.stringify(pkg.version),
  },
  server: { host: "127.0.0.1", port: 1430, strictPort: true },
  build: {
    target: "es2022",
    rollupOptions: {
      input: {
        home: page("./index.html"),
        privacy: page("./privacy/index.html"),
        terms: page("./terms/index.html"),
      },
    },
  },
});
