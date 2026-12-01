// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-gui (ts-rs).
// Ne pas modifier manuellement.

import type { NativeSecretImportState } from "./NativeSecretImportState";

export type NativeSecretImportOutcome = { 
/**
 * Identifiant de session d'import `BeginSecretImport`.
 */
import_session_id: string, 
/**
 * Identifiant logique de la référence de secret ciblée.
 */
secret_ref_id: string, 
/**
 * État final de la capture native.
 */
state: NativeSecretImportState, 
/**
 * Nombre d'octets acceptés et persistés côté hôte (`0` hors état `completed`).
 */
byte_length_accepted: number, };
