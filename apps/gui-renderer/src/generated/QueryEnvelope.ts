// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { ProtocolVersion } from "./ProtocolVersion";

export type QueryEnvelope = { 
/**
 * Version du protocole (doit être `unleash.ipc.v2`).
 */
protocol_version: ProtocolVersion, 
/**
 * Identifiant de corrélation de la requête.
 */
request_id: string, 
/**
 * Nom canonique de la requête (ex: `GetAgent`).
 */
query_type: string, 
/**
 * Périmètre projet optionnel.
 */
project_id: string | null, 
/**
 * Paramètres typés de la lecture (objet JSON).
 */
payload: Record<string, unknown>, };
