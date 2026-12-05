// SPDX-License-Identifier: Apache-2.0
// Ce fichier a été généré automatiquement par unleash-protocol (ts-rs).
// Ne pas modifier manuellement.

import type { AutomationDataValidationReportProjection } from "./AutomationDataValidationReportProjection";

export type AutomationDataRevisionProjection = { 
/**
 * Identifiant immuable de révision de données.
 */
data_revision_id: string, 
/**
 * Liaison source d'origine.
 */
source_binding_id: string, 
/**
 * Révision parente éventuelle en cas de correction.
 */
parent_data_revision_id?: string | null, 
/**
 * Provenance de correction éventuelle.
 */
correction_provenance_ref?: string | null, 
/**
 * Empreinte du schéma.
 */
schema_hash: string, 
/**
 * Empreinte du profil de parser.
 */
parser_profile_hash: string, 
/**
 * Empreinte SHA-256 du contenu stocké.
 */
content_hash: string, 
/**
 * Nombre de lignes importées.
 */
row_count: number, 
/**
 * Reçu de validation associé.
 */
validation_receipt_id: string, 
/**
 * Rapport de validation éventuel.
 */
validation_report_id?: string | null, 
/**
 * Rapport retenu et vérifié dans le même snapshot, sans contenu CSV.
 * Présent avec null tant que `ValidateAutomationData` n'a pas retenu de rapport.
 */
validation_report: AutomationDataValidationReportProjection | null, 
/**
 * Horodatage UTC de création (millisecondes).
 */
created_at_ms: number, };
