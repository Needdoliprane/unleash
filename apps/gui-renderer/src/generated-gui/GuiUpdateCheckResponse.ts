// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-gui (ts-rs).
// Ne pas modifier manuellement.

import type { GuiUpdateCheckStatus } from "./GuiUpdateCheckStatus";

export type GuiUpdateCheckResponse = { 
/**
 * Disponibilité observée (`up_to_date` ou `update_available`).
 */
status: GuiUpdateCheckStatus, 
/**
 * Version `SemVer` courante.
 */
current_version: string, 
/**
 * Version `SemVer` signée dans le manifeste.
 */
target_version: string, 
/**
 * Identifiant de clé Ed25519 vérifié.
 */
key_id: string, 
/**
 * URL vérifiée de l'artefact.
 */
artifact_url: string, 
/**
 * Empreinte SHA-256 attendue de l'artefact.
 */
artifact_sha256: string, };
