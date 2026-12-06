import { readFileSync } from "node:fs";
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [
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
    css: { include: [/\/src\/spaces\/chat\/chat\.css\?raw$/] },
    testTimeout: 20_000,
  },
});
