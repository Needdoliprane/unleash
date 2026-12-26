// SPDX-License-Identifier: Apache-2.0
import { readFileSync } from "node:fs";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

const isVitest = Boolean(process.env.VITEST);

export default defineConfig({
  plugins: [
    ...(isVitest ? [] : [tailwindcss()]),
    react(),
    {
      name: "virtual-styles-raw",
      resolveId(id) {
        if (
          id === "virtual:tokens-css" ||
          id === "virtual:app-css" ||
          id === "virtual:workflow-graph-css" ||
          id === "virtual:hierarchy-panel-css"
        ) {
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
        if (id === "\0virtual:workflow-graph-css") {
          return `export default ${JSON.stringify(readFileSync(new URL("./src/components/workflows/workflowGraph.css", import.meta.url), "utf8"))};`;
        }
        if (id === "\0virtual:hierarchy-panel-css") {
          return `export default ${JSON.stringify(readFileSync(new URL("./src/components/HierarchyPanel.css", import.meta.url), "utf8"))};`;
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
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks(id) {
          if (!id.includes("/node_modules/")) return;
          if (id.includes("/@xterm/")) return "terminal-emulator";
          if (
            id.includes("/@codemirror/") ||
            id.includes("/style-mod/") ||
            id.includes("/crelt/")
          ) {
            return "code-editor";
          }
          if (id.includes("/recharts/") || id.includes("/d3-") || id.includes("/victory-vendor/")) {
            return "dataviz";
          }
          if (id.includes("/lucide-react/")) return "icons";
          if (id.includes("/react-aria-components/")) return "accessible-controls";
          if (
            id.includes("/@react-aria/") ||
            id.includes("/@react-stately/") ||
            id.includes("/react-aria/") ||
            id.includes("/react-stately/")
          ) {
            return "accessible-behavior";
          }
          if (id.includes("/@internationalized/")) return "internationalization";
          if (id.includes("/react/") || id.includes("/react-dom/") || id.includes("/scheduler/")) {
            return "react-runtime";
          }
        },
      },
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./src/test/setup.ts"],
    exclude: ["**/node_modules/**", "**/dist/**", "e2e/**"],
    css: { include: [/\/src\/spaces\/chat\/chat\.css\?raw$/] },
    testTimeout: 20_000,
    coverage: {
      provider: "v8",
      reportsDirectory: "coverage",
      reporter: ["text-summary", "json-summary", "lcov"],
      include: ["src/**/*.{ts,tsx}"],
      exclude: [
        "src/generated/**",
        "src/generated-gui/**",
        "src/__tests__/**",
        "src/test/**",
        "src/data/m0Fixtures.ts",
        "src/main.tsx",
        "src/vite-env.d.ts",
        "**/*.d.ts",
        "**/*.test.{ts,tsx}",
        "**/*.spec.{ts,tsx}",
      ],
      thresholds: {
        branches: 81.5,
        lines: 86.0,
      },
    },
  },
});
