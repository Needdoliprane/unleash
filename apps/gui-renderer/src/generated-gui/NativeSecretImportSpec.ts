// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-gui (ts-rs).
// Ne pas modifier manuellement.

export type NativeSecretImportSpec = { 
/**
 * Identifiant de session retourné par `BeginSecretImport` (`1..=128` octets).
 */
import_session_id: string, 
/**
 * Identifiant logique non secret de la référence de secret ciblée (`1..=128` octets).
 */
secret_ref_id: string, 
/**
 * Libellé non secret présenté à l'utilisateur dans l'invite native (`1..=256` octets).
 */
prompt_label: string, 
/**
 * Intention métier non secrète (ex. `BeginSecretImport:openai`, `1..=512` octets).
 */
purpose: string, 
/**
 * Plafond optionnel en octets (`1..=65536`, défaut : `DEFAULT_MAX_SECRET_BYTES`).
 */
max_bytes: number | null, };
