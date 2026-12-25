// SPDX-License-Identifier: Apache-2.0

import { redactSecretsForAiPrompt } from "./secretRedaction";

export type ExportableChatMessage = {
  readonly role: string;
  readonly body: string;
  readonly createdAt?: number | string | null;
  readonly model?: string | null;
};

export function sanitizeFilenameSegment(raw: string, fallback: string): string {
  const cleaned = raw
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return cleaned.length > 0 ? cleaned : fallback;
}

function formatExportTimestamp(value: number | string | null | undefined, exact = false): string {
  if (value === null || value === undefined) {
    return new Date().toLocaleString("fr-FR");
  }
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  const local = date.toLocaleString("fr-FR");
  return exact ? `${local} [${date.toISOString()}]` : local;
}

export function buildChatMarkdown({
  title,
  projectName,
  modelLabel,
  messages,
}: {
  readonly title: string;
  readonly projectName?: string | null;
  readonly modelLabel?: string | null;
  readonly messages: readonly ExportableChatMessage[];
}): string {
  const lines: string[] = [
    `# ${title.trim() || "Conversation OVPT Unleash"}`,
    "",
    `- **Date d’export** : ${formatExportTimestamp(Date.now())}`,
  ];
  if (projectName) {
    lines.push(`- **Projet** : ${projectName}`);
  }
  if (modelLabel) {
    lines.push(`- **Modèle actif** : ${modelLabel}`);
  }
  lines.push(`- **Messages** : ${String(messages.length)}`, "", "---", "");

  if (messages.length === 0) {
    lines.push("_Aucun message enregistré dans cette conversation._", "");
  } else {
    for (const msg of messages) {
      const speaker =
        msg.role === "assistant"
          ? `Assistant${msg.model ? ` (${msg.model})` : ""}`
          : msg.role === "system"
            ? "Système"
            : "Vous";
      const when =
        msg.createdAt !== null && msg.createdAt !== undefined
          ? ` · ${formatExportTimestamp(msg.createdAt, true)}`
          : "";
      const safeBody = redactSecretsForAiPrompt(msg.body).redacted;
      lines.push(`## ${speaker}${when}`, "", safeBody, "");
    }
  }

  return lines.join("\n");
}

export function buildWorkflowMarkdown({
  name,
  description,
  modelPolicy,
  steps,
  sourceJson,
}: {
  readonly name: string;
  readonly description?: string | null;
  readonly modelPolicy?: string | null;
  readonly steps: readonly {
    readonly id: string;
    readonly label: string;
    readonly kind: string;
    readonly detail?: string | null;
  }[];
  readonly sourceJson?: string | null;
}): string {
  const policyLabel =
    modelPolicy === "forbidden"
      ? "Sans appel IA (exécution déterministe)"
      : modelPolicy === "local_only"
        ? "Modèle local uniquement"
        : "Modèle autorisé sous budget borné";

  const lines: string[] = [
    `# Workflow : ${name.trim() || "Workflow sans titre"}`,
    "",
    `- **Exporté le** : ${formatExportTimestamp(Date.now())}`,
    `- **Politique IA** : ${policyLabel}`,
    `- **Nombre d’étapes** : ${String(steps.length)}`,
  ];
  if (description && description.trim().length > 0) {
    lines.push("", "## Objectif", "", redactSecretsForAiPrompt(description.trim()).redacted);
  }
  lines.push("", "## Étapes", "");
  if (steps.length === 0) {
    lines.push("_Aucune étape structurée détectée._");
  } else {
    steps.forEach((step, idx) => {
      lines.push(
        `${String(idx + 1)}. **${step.label}** (${step.kind})${step.detail ? ` — ${step.detail}` : ""}`,
      );
    });
  }

  if (sourceJson && sourceJson.trim().length > 0) {
    const safeSource = redactSecretsForAiPrompt(sourceJson).redacted;
    lines.push("", "## Définition complète", "", "```json", safeSource, "```", "");
  }

  return lines.join("\n");
}

function triggerTextDownload(filename: string, content: string, mimeType: string): boolean {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return false;
  }
  try {
    const blob = new Blob([content], { type: mimeType });
    const url = URL.createObjectURL(blob);
    window.setTimeout(() => {
      URL.revokeObjectURL(url);
    }, 1000);
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    link.rel = "noopener";
    link.style.display = "none";
    document.body.appendChild(link);
    try {
      link.click();
      return true;
    } finally {
      link.remove();
    }
  } catch {
    return false;
  }
}

export function downloadMarkdownFile(filename: string, content: string): boolean {
  const safeName = filename.endsWith(".md") ? filename : `${filename}.md`;
  return triggerTextDownload(safeName, content, "text/markdown;charset=utf-8");
}

export function downloadJsonFile(filename: string, content: string): boolean {
  const safeName = filename.endsWith(".json") ? filename : `${filename}.json`;
  const safeContent = redactSecretsForAiPrompt(content).redacted;
  return triggerTextDownload(safeName, safeContent, "application/json;charset=utf-8");
}
