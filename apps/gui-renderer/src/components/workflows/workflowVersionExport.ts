// SPDX-License-Identifier: Apache-2.0

import type { TransportAdapter } from "../../ipc/types";
import { UUID_PATTERN } from "../../ipc/uuid";
import { asOptionalRecord, asRecord, type SpaceCommandState } from "../../spaces/shared";

const SHA256_PATTERN = "sha256:[0-9a-f]{64}";
export const VERSION_DIGEST = new RegExp(`^${SHA256_PATTERN}$`, "u");
const EXPORT_REF = new RegExp(`^export:(${UUID_PATTERN}):(${SHA256_PATTERN})$`, "u");
const BLOCK_BYTES = 256 * 1024;
const MAX_BUNDLE_BYTES = 4 * 1024 * 1024;

export function readWorkflowExportRef(state: SpaceCommandState): string | null {
  if (state.kind !== "receipt" && state.kind !== "outcome_unknown") return null;
  const inspection =
    state.kind === "outcome_unknown" ? asOptionalRecord(state.inspectedReceipt) : null;
  const receipt =
    state.kind === "receipt"
      ? state.receipt
      : inspection?.lineage_status === "current"
        ? asOptionalRecord(inspection.receipt)
        : null;
  const reference = receipt?.result_ref;
  if (!receipt || typeof reference !== "string") return null;
  const [, exportId] = EXPORT_REF.exec(reference) ?? [];
  return exportId &&
    receipt.state === "completed" &&
    receipt.command_id === state.command.command_id &&
    receipt.aggregate_id === exportId
    ? reference
    : null;
}

export async function readWorkflowVersionExport(
  transport: TransportAdapter,
  projectId: string,
  versionId: string,
  versionDigest: string,
  reference: string,
  signal: AbortSignal,
): Promise<Record<string, unknown>> {
  return readVersionExport(
    transport,
    projectId,
    projectId,
    "workflow_version",
    versionId,
    versionDigest,
    reference,
    signal,
  );
}

export async function readRegistryVersionExport(
  transport: TransportAdapter,
  projectId: string | null,
  artifactProjectId: string | null,
  kind: "skill" | "role",
  versionId: string,
  versionDigest: string,
  reference: string,
  signal: AbortSignal,
  registryVersionKey: string,
): Promise<Record<string, unknown>> {
  return readVersionExport(
    transport,
    projectId,
    artifactProjectId,
    kind,
    versionId,
    versionDigest,
    reference,
    signal,
    registryVersionKey,
  );
}

async function readVersionExport(
  transport: TransportAdapter,
  projectId: string | null,
  artifactProjectId: string | null,
  kind: "workflow_version" | "skill" | "role",
  versionId: string,
  versionDigest: string,
  reference: string,
  signal: AbortSignal,
  artifactVersionKey: string = versionId,
): Promise<Record<string, unknown>> {
  const [, exportId, exportDigest] = EXPORT_REF.exec(reference) ?? [];
  if (!exportId || !exportDigest) throw new Error("Référence de l’export invalide.");

  let bytes: Uint8Array<ArrayBuffer> | null = null;
  let offset = 0;
  do {
    signal.throwIfAborted();
    const response = await transport.executeQuery("ReadArtifact", {
      project_id: projectId,
      payload: { artifact_ref: reference, offset_bytes: offset, limit_bytes: BLOCK_BYTES },
    });
    signal.throwIfAborted();
    const block = asRecord(response.result);
    const artifact = asOptionalRecord(block.artifact_ref);
    const size = artifact?.size_bytes;
    if (
      (block.project_id ?? null) !== artifactProjectId ||
      artifact?.kind !== "artifact_export" ||
      artifact.export_id !== exportId ||
      artifact.digest !== exportDigest ||
      artifact.media_type !== "application/json" ||
      typeof size !== "number" ||
      !Number.isSafeInteger(size) ||
      size <= 0 ||
      block.offset_bytes !== offset ||
      typeof block.data_base64 !== "string" ||
      block.data_base64.length > 4 * Math.ceil(BLOCK_BYTES / 3)
    ) {
      throw new Error("L’artefact relu ne correspond pas au reçu d’export.");
    }
    if (size > MAX_BUNDLE_BYTES) {
      throw new Error("L’export dépasse la taille que cette vue peut afficher.");
    }
    const data = atob(block.data_base64);
    const end = offset + data.length;
    bytes ??= new Uint8Array(size);
    if (
      bytes.length !== size ||
      data.length !== Math.min(BLOCK_BYTES, size - offset) ||
      block.next_offset_bytes !== (end < size ? end : null)
    ) {
      throw new Error("Le bloc de l’export est incomplet ou hors séquence.");
    }
    for (let index = 0; index < data.length; index += 1) {
      bytes[offset + index] = data.charCodeAt(index);
    }
    offset = end;
  } while (offset < bytes.length);

  // Le daemon vérifie déjà le CAS à chaque lecture. Vérifier aussi les octets assemblés
  // dans les WebViews qui exposent Web Crypto.
  const webCrypto: Partial<Crypto> = globalThis.crypto;
  if (webCrypto.subtle) {
    const hash = new Uint8Array(await webCrypto.subtle.digest("SHA-256", bytes));
    const hex = Array.from(hash, (byte) => byte.toString(16).padStart(2, "0")).join("");
    if (exportDigest !== `sha256:${hex}`) throw new Error("Empreinte de l’export incohérente.");
  }
  const bundle = asRecord(JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)));
  const target = asOptionalRecord(bundle.target_ref);
  const artifact = asOptionalRecord(bundle.artifact);
  if (
    bundle.schema_version !== 1 ||
    bundle.kind !== "bundle_export" ||
    bundle.export_id !== exportId ||
    bundle.secrets_redacted !== true ||
    target?.kind !== (kind === "workflow_version" ? kind : `${kind}_version`) ||
    target.id !== versionId ||
    target.digest !== versionDigest ||
    artifact?.kind !== kind ||
    artifact[kind === "workflow_version" ? "workflow_version_id" : "registry_version_id"] !==
      artifactVersionKey ||
    artifact.content_hash !== versionDigest
  ) {
    throw new Error("L’export ne correspond pas à la version demandée.");
  }
  return asRecord(artifact.document);
}
