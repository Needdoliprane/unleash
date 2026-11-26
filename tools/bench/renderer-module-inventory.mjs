// SPDX-License-Identifier: Apache-2.0
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { resolve, sep } from "node:path";
import { build } from "vite";

const rootPrefix = process.cwd() + sep;
const result = await build();
const outputs = Array.isArray(result) ? result : [result];
const chunks = [];

for (const { output } of outputs) {
  if (!Array.isArray(output)) {
    throw new Error("La construction Vite doit produire des fichiers et terminer.");
  }

  for (const chunk of output) {
    if (chunk.type !== "chunk") continue;

    const bytes = await readFile(resolve("dist", chunk.fileName));
    if (!bytes.equals(Buffer.from(chunk.code, "utf8"))) {
      throw new Error(`Code Rollup et fichier dist différents pour ${chunk.fileName}.`);
    }

    const modules = Object.keys(chunk.modules)
      .sort()
      .map((id) => ({
        id: id.replaceAll(rootPrefix, ""),
        renderedLength: chunk.modules[id].renderedLength,
      }));
    chunks.push({
      file: chunk.fileName,
      sha256: createHash("sha256").update(bytes).digest("hex"),
      modules,
    });
  }
}

if (chunks.length === 0) {
  throw new Error("La construction Vite ne contient aucun chunk JavaScript.");
}

console.log(`__UNLEASH_RENDERER_MODULES__ ${JSON.stringify({ chunks })}`);
