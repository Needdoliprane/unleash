// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

export type ChatDefaultProfileChange = { "operation": "set", 
/**
 * UUID non nul du profil.
 */
profile_id: string, 
/**
 * Version exacte du profil dans le domaine des entiers JSON.
 */
profile_version: number, } | { "operation": "clear", };
