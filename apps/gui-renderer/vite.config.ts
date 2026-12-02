import { readFileSync } from "node:fs";
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [
    react(),
    {
      name: "virtual-styles-raw",
      resolveId(id) {
        if (id === "virtual:tokens-css" || id === "virtual:app-css") {
          return `\0${id}`;
        }
        return null;
      },
      load(id) {
        if (id === "\0virtual:tokens-css") {
          return `export default ${JSON.stringify(readFileSync(new URL("./src/styles/tokens.css", import.meta.url), "utf8"))};`;
        }
        if (id === "\0virtual:app-css") {
          return `export default ${JSON.stringify(readFileSync(new URL("./src/styles/app.css", import.meta.url), "utf8"))};`;
        }
        return null;
      },
    },
  ],
  base: "./",
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./src/test/setup.ts"],
    css: false,
    testTimeout: 20_000,
  },
});
