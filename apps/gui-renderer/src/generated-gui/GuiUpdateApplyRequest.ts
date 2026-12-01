// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-gui (ts-rs).
// Ne pas modifier manuellement.

export type GuiUpdateApplyRequest = { 
/**
 * Canal de distribution souhaité (`"stable"` par défaut, ou `"beta"`).
 */
channel: string | null, 
/**
 * Si `true`, valide signature, téléchargement et SHA-256 sans muter la cible hôte.
 */
dry_run: boolean, 
/**
 * Version cible `SemVer` optionnelle confirmée par l'utilisateur avant application.
 */
expected_target_version: string | null, };
