// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-gui (ts-rs).
// Ne pas modifier manuellement.

import type { GuiUpdateApplyStatus } from "./GuiUpdateApplyStatus";

export type GuiUpdateApplyResponse = { 
/**
 * Statut d'exécution (`applied` ou `dry_run`).
 */
status: GuiUpdateApplyStatus, 
/**
 * Version `SemVer` précédemment installée.
 */
current_version: string, 
/**
 * Version `SemVer` cible vérifiée ou appliquée.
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
 * Empreinte SHA-256 vérifiée de l'artefact.
 */
artifact_sha256: string, 
/**
 * Indique si aucun fichier cible n'a été modifié (`dry_run`).
 */
dry_run: boolean, 
/**
 * Indique si la sauvegarde de rollback a été nettoyée après confirmation.
 */
backup_cleaned: boolean, };
